use oximg::pipeline;

use std::collections::HashMap;
use std::path::PathBuf;

// glibc's per-thread arenas inflate RSS several-fold on Linux under a
// multi-threaded allocation-heavy load; mimalloc returns memory promptly
// and behaves consistently across threads.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::{HeaderValue, StatusCode, header, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::sync::{Semaphore, watch};

use oximg::pipeline::{Align, CropAnchor, ImageFormat, ResizeMode};

// The format is the one *resolved* before keying (explicit @fmt token,
// else Accept negotiation, else None = source format), never the raw
// Accept header — so cardinality stays bounded and negotiated requests
// coalesce with explicit ones. The filename is token-stripped. Known
// boundary: None never coalesces with Some(X) even when X is the actual
// source format — the source format is untrusted before sniffing, so
// merging them pre-sniff would mislabel Content-Types; cost is capped
// at one extra flight per hot (w, h, file). The quality slot is the
// per-request override (None = the process-wide QUALITY default) —
// different qualities are different bytes and must never coalesce.
// The resize mode is part of the key for the same reason: a crop and a
// fit of one file in flight together are different outputs.
type FlightKey = (
    u32,
    u32,
    ResizeMode,
    String,
    Option<ImageFormat>,
    Option<u8>,
);
type FlightResult = Result<(Bytes, &'static str), (StatusCode, String)>;
type FlightMap = Mutex<HashMap<FlightKey, watch::Receiver<Option<FlightResult>>>>;

/// Where sources come from when OXIMG_SOURCE_BASE_URL is set. The
/// scheme selects the transport: http(s):// is the anonymous HTTP
/// mode, gs:// reads a private GCS bucket with GCP-attached
/// credentials, and s3:// reads a private S3 or S3-compatible bucket
/// with static AWS keys (issue #11). The base is operator-configured,
/// so user input never chooses the host (no SSRF surface).
#[derive(Clone)]
enum SourceMode {
    Http(Arc<str>),
    Gcs {
        bucket: Arc<str>,
        prefix: Option<Arc<str>>,
    },
    S3 {
        bucket: Arc<str>,
        prefix: Option<Arc<str>>,
    },
}

#[derive(Clone)]
struct App {
    /// OXIMG_LOG=request also logs successes; failures always log.
    log_requests: bool,
    images_dir: Arc<PathBuf>,
    source: Option<SourceMode>,
    cpu_slots: Arc<Semaphore>,
    /// Bounds concurrent origin fetches (OXIMG_FETCH_CONCURRENCY).
    /// Fetches hold no CPU permit (issue #22), so without their own
    /// bound N concurrent downloads x OXIMG_MAX_SOURCE_BYTES of buffer
    /// would be a new unbounded-memory class — exactly what issue #17
    /// finished cleaning up.
    fetch_slots: Arc<Semaphore>,
    /// Total CPU permits (= core count); the /metrics permits-in-use
    /// gauge is workers minus available permits at scrape time.
    workers: usize,
    quality: f32,
    encoder: pipeline::Encoder,
    resize_threads: usize,
    // Singleflight: concurrent identical requests are processed once and
    // share the result, absorbing cache stampedes on hot images.
    inflight: Arc<FlightMap>,
    signing: Option<Arc<Signing>>,
    // OXIMG_AUTO_FORMAT preference order for Accept negotiation; empty =
    // negotiation off (and no Vary header, exactly the pre-feature
    // response shape).
    auto_format: Arc<[ImageFormat]>,
    // OXIMG_OPTIONS_PREFIX: where the Cloudflare-style option route is
    // mounted (e.g. "/image", "/cdn-cgi/image"); None = not mounted.
    options_prefix: Option<Arc<str>>,
}

/// imgproxy-style URL signing: base64url(HMAC-SHA256(key, salt || path)),
/// with key and salt supplied hex-encoded. When configured, only
/// /{signature}/resize/... URLs are served.
#[derive(Clone)]
struct Signing {
    key: Vec<u8>,
    salt: Vec<u8>,
}

impl Signing {
    /// A security knob must fail closed: any set-but-undecodable
    /// key/salt is a fatal configuration error, never a silently
    /// unsigned server. Unset or empty values mean "signing off".
    fn from_env() -> Result<Option<Self>, String> {
        Self::from_values(
            std::env::var("OXIMG_KEY").ok().as_deref(),
            std::env::var("OXIMG_SALT").ok().as_deref(),
        )
    }

    fn from_values(key: Option<&str>, salt: Option<&str>) -> Result<Option<Self>, String> {
        fn decode(name: &str, v: Option<&str>) -> Result<Option<Vec<u8>>, String> {
            let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else {
                return Ok(None);
            };
            if v.len() % 2 != 0 {
                return Err(format!("{name} is not valid hex (odd length)"));
            }
            (0..v.len())
                .step_by(2)
                .map(|i| {
                    u8::from_str_radix(&v[i..i + 2], 16)
                        .map_err(|_| format!("{name} is not valid hex"))
                })
                .collect::<Result<Vec<u8>, String>>()
                .map(Some)
        }
        match (decode("OXIMG_KEY", key)?, decode("OXIMG_SALT", salt)?) {
            (Some(key), Some(salt)) => Ok(Some(Signing { key, salt })),
            (None, None) => Ok(None),
            _ => Err("OXIMG_KEY and OXIMG_SALT must both be set to enable signing".into()),
        }
    }

    fn verify(&self, signature: &str, path: &str) -> bool {
        use hmac::Mac;
        use hmac::digest::KeyInit;
        let Ok(mut mac) = hmac::Hmac::<sha2::Sha256>::new_from_slice(&self.key) else {
            return false;
        };
        mac.update(&self.salt);
        mac.update(path.as_bytes());
        let Some(sig) = base64url_decode(signature) else {
            return false;
        };
        mac.verify_slice(&sig).is_ok()
    }
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut rev = [255u8; 256];
    for (i, &c) in ALPHABET.iter().enumerate() {
        rev[c as usize] = i as u8;
    }
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        let v = rev[c as usize];
        if v == 255 {
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Startup setting: unset means the default, set-but-unparseable is a
/// fatal configuration error (fail closed, like the signing config).
fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    match std::env::var(key) {
        Err(_) => default,
        Ok(v) if v.trim().is_empty() => default,
        Ok(v) => v.trim().parse().unwrap_or_else(|_| {
            eprintln!("oximg: fatal: {key}={v:?} is not a valid value");
            std::process::exit(2);
        }),
    }
}

mod cli;
mod metrics;
mod options;

/// Keep a request's large buffers in the heap between requests.
///
/// glibc serves allocations above `M_MMAP_THRESHOLD` (128 KiB at start)
/// with a fresh `mmap`, and returns a heap top above `M_TRIM_THRESHOLD`
/// to the kernel on free. A request's decode, resize and encode buffers
/// straddle both lines, so requests faulted their working set back in:
/// on DIV2K fit 512 (Zen 4), ~350 minor faults and 2.2 Mcyc of kernel
/// time per request one at a time, and still ~200 per request under
/// concurrency. glibc raises both thresholds after freeing a large
/// mapped chunk, but only from the sizes it happens to see, so whether
/// a process kept its pages depended on its allocation history.
///
/// Pinning the thresholds makes reuse deterministic. 32 MiB is glibc's
/// own ceiling for the dynamic mmap threshold, so a large source keeps
/// the behaviour it already got by accident; a 4 MiB pin measured worse
/// there (666 faults per 7360x4912 request against 0.2). Without a cap
/// on the arena count, each thread's arena would then keep its own high
/// water mark: +24-37% peak RSS under 16-24 concurrent requests. Two
/// arenas keep peak RSS where it was. What a burst leaves resident is
/// no longer handed back afterwards; the peak is the budget either way.
///
/// An operator who sets any `glibc.malloc.*` tunable keeps full
/// control: then nothing is pinned here.
#[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
fn pin_glibc_malloc() {
    if std::env::var("GLIBC_TUNABLES").is_ok_and(|v| v.contains("glibc.malloc.")) {
        return;
    }
    use std::ffi::c_int;
    unsafe extern "C" {
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }
    // <malloc.h>
    const M_TRIM_THRESHOLD: c_int = -1;
    const M_MMAP_THRESHOLD: c_int = -3;
    const M_ARENA_MAX: c_int = -8;
    // SAFETY: mallopt only adjusts allocator parameters, and this runs
    // before the runtime starts any thread.
    unsafe {
        mallopt(M_MMAP_THRESHOLD, 32 << 20);
        mallopt(M_TRIM_THRESHOLD, 64 << 20);
        mallopt(M_ARENA_MAX, 2);
    }
}

fn main() -> anyhow::Result<()> {
    // Minimal, dependency-free subcommand dispatch. `serve` is the
    // default — bare `oximg` keeps every existing deployment and the
    // Docker CMD working; the server takes all its real configuration
    // from the environment. `resize`/`probe` are the one-shot CLI over
    // the same pipeline.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") => {
            if args.len() > 1 {
                eprintln!(
                    "oximg: serve takes no arguments (configuration is via \
                     environment variables; try --help)"
                );
                std::process::exit(2);
            }
        }
        Some("resize") => return cli::resize(&args[1..]),
        Some("strip") => return cli::strip(&args[1..]),
        Some("probe") => return cli::probe(&args[1..]),
        Some("-V" | "--version") => {
            println!("oximg {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("-h" | "--help") => {
            cli::print_help();
            return Ok(());
        }
        Some(other) => {
            eprintln!("oximg: unknown command {other:?} (try --help)");
            std::process::exit(2);
        }
    }
    if let Err(e) = oximg::config_validate() {
        eprintln!("oximg: fatal: {e}");
        std::process::exit(2);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
    pin_glibc_malloc();
    // CPU permits: OXIMG_WORKERS pins the count explicitly; unset
    // follows what the container observes — which is the right answer
    // nearly everywhere, including quota-scheduled platforms (Cloud
    // Run cpu=1 observes 2 CPUs because cpu is a time budget, not a
    // core count; pinning to the billed number measured 17-36% slower,
    // issue #10). The knob exists for the shapes that genuinely want a
    // different count: noisy-neighbor hosts, tail-latency-over-
    // throughput deployments, or platforms where observed parallelism
    // is unrelated to what is available. Verify with the
    // oximg_cpu_workers gauge when metrics are on.
    let workers = match std::env::var("OXIMG_WORKERS") {
        Err(_) => std::thread::available_parallelism()?.get(),
        Ok(v) if v.trim().is_empty() => std::thread::available_parallelism()?.get(),
        Ok(v) => v
            .trim()
            .parse()
            .ok()
            .filter(|n| (1..=512).contains(n))
            .unwrap_or_else(|| {
                eprintln!("oximg: fatal: OXIMG_WORKERS={v:?} must be 1-512");
                std::process::exit(2);
            }),
    };
    warn_if_unquota_ed(workers);
    // Fetch concurrency (issue #22): origin fetches run on the blocking
    // pool *without* a CPU permit, so they need their own bound — the
    // memory hazard is fetch slots x OXIMG_MAX_SOURCE_BYTES of buffered
    // source. The default gives each permit enough fetch overlap to
    // absorb an 8-wide srcset burst at production-like fetch shares
    // (bench/permit-lab); deployments with slow origins and thin
    // encodes (high RTT/encode ratios) are the ones that want it
    // raised.
    let fetch_limit = match std::env::var("OXIMG_FETCH_CONCURRENCY") {
        Err(_) => (workers * 4).min(256),
        Ok(v) if v.trim().is_empty() => (workers * 4).min(256),
        Ok(v) => v
            .trim()
            .parse()
            .ok()
            .filter(|n| (1..=1024).contains(n))
            .unwrap_or_else(|| {
                eprintln!("oximg: fatal: OXIMG_FETCH_CONCURRENCY={v:?} must be 1-1024");
                std::process::exit(2);
            }),
    };
    // Cap the blocking pool at CPU slots + a little IO headroom: this
    // bounds the number of thread-local scratch copies (tokio's default
    // of 512 threads would multiply RSS). Fetches no longer figure in
    // the sizing — they are awaited on the async client and occupy no
    // thread while they wait (the brief issue #22 shape ran each
    // download on this pool and had to grow it by the fetch bound).
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(workers + 4)
        .build()?
        .block_on(async_main(workers, fetch_limit))
}

/// A container with many visible CPUs and *no* cgroup CPU quota sizes
/// its permit count to the host — which on Kubernetes is what a pod
/// with only `requests.cpu` set gets: the node's core count, while
/// being scheduled for a fraction of one core. That is the one shape
/// where the default is dangerous rather than merely surprising, and
/// nothing in the pod spec looks wrong: it presents as memory
/// pressure, since peak memory is permits x per-request decode cost
/// (see OXIMG_MAX_DECODED_BYTES). A 64-core node would admit 64
/// concurrent decodes.
///
/// One startup line, only when both conditions hold, naming the two
/// fixes. Advisory: the default stays what it is, because a real
/// 64-core host *should* use 64 permits (issue #20).
#[cfg(target_os = "linux")]
fn warn_if_unquota_ed(workers: usize) {
    const MANY: usize = 8;
    if workers < MANY {
        return;
    }
    // cgroup v2 first, then v1; "max" (or an absent file) means no
    // quota, so the count came from the host, not from a share.
    let v2 = std::fs::read_to_string("/sys/fs/cgroup/cpu.max").ok();
    let quota_set = match v2 {
        Some(v) => !v.split_whitespace().next().is_none_or(|q| q == "max"),
        None => std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_quota_us")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .is_some_and(|q| q > 0),
    };
    if quota_set {
        return;
    }
    // A cpuset smaller than the machine is somebody constraining this
    // deliberately — Kubernetes' static CPU-manager policy gives a pod
    // exclusive cores that way, and its permit count is then correct.
    // The dangerous shape is specifically "nothing constrained us", so
    // only warn when the permits cover every CPU present.
    let present = std::fs::read_to_string("/sys/devices/system/cpu/present")
        .ok()
        .and_then(|v| {
            let last = v
                .trim()
                .rsplit(&[',', '-'][..])
                .next()?
                .parse::<usize>()
                .ok()?;
            Some(last + 1)
        });
    if present.is_some_and(|n| workers < n) {
        return;
    }
    eprintln!(
        "oximg: note: {workers} CPU permits from host parallelism, with no cgroup \
         CPU quota visible. On Kubernetes a pod with only requests.cpu set gets the \
         node's core count this way, and peak memory is permits x per-request decode \
         cost — set limits.cpu (a whole number) or OXIMG_WORKERS if that is not what \
         you meant."
    );
}

#[cfg(not(target_os = "linux"))]
fn warn_if_unquota_ed(_workers: usize) {}

async fn async_main(workers: usize, fetch_limit: usize) -> anyhow::Result<()> {
    let port: u16 = env_or("PORT", 8081);
    let images_dir =
        PathBuf::from(std::env::var("IMAGES_DIR").unwrap_or_else(|_| "./images".to_string()));

    let app = App {
        images_dir: Arc::new(images_dir.clone()),
        source: source_mode_from_env(),
        cpu_slots: Arc::new(Semaphore::new(workers)),
        fetch_slots: Arc::new(Semaphore::new(fetch_limit)),
        workers,
        quality: env_or("QUALITY", 80.0),
        encoder: pipeline::Encoder::from_preset(
            std::env::var("PRESET").as_deref().unwrap_or("jpegli"),
        ),
        resize_threads: env_or("OXIMG_PAR", 1),
        inflight: Arc::new(Mutex::new(HashMap::new())),
        log_requests: log_requests_from_env(),
        signing: Signing::from_env()
            .unwrap_or_else(|e| {
                eprintln!("oximg: fatal: {e}");
                std::process::exit(2);
            })
            .map(Arc::new),
        auto_format: auto_format_from_env().into(),
        options_prefix: options_prefix_from_env().map(Arc::from),
    };
    if app.signing.is_some() {
        eprintln!("oximg: URL signing enabled");
    }
    if let Some(SourceMode::Gcs { bucket, prefix }) = &app.source {
        // Fail closed at boot: a gs:// mode without reachable
        // credentials must refuse to start, not 502 on the first
        // cache miss. One local metadata-server round trip.
        if let Err(e) = pipeline::gcs_startup() {
            eprintln!("oximg: fatal: {e}");
            std::process::exit(2);
        }
        match prefix {
            Some(p) => eprintln!("oximg: gcs source enabled (bucket {bucket:?}, prefix {p:?})"),
            None => eprintln!("oximg: gcs source enabled (bucket {bucket:?})"),
        }
    }
    if let Some(SourceMode::S3 { bucket, prefix }) = &app.source {
        // Reject confirmed setup/transport faults before listening.
        // Ambiguous AccessDenied warns; it cannot establish read permission.
        if let Err(e) = pipeline::s3_startup(bucket, prefix.as_deref()) {
            eprintln!("oximg: fatal: {e}");
            std::process::exit(2);
        }
        match prefix {
            Some(p) => eprintln!("oximg: s3 source enabled (bucket {bucket:?}, prefix {p:?})"),
            None => eprintln!("oximg: s3 source enabled (bucket {bucket:?})"),
        }
    }
    if !app.auto_format.is_empty() {
        eprintln!(
            "oximg: Accept negotiation enabled ({})",
            app.auto_format
                .iter()
                .map(|f| f.content_type())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let mut router = Router::new()
        .route("/health", get(async || "ok"))
        // {*file} spans path separators, so sources organized in
        // directories (IMAGES_DIR trees, S3-style prefixes behind
        // OXIMG_SOURCE_BASE_URL) are addressable; validate_source_path
        // guards what the wider capture lets in.
        // `.options(...)` on the same routes so a CORS preflight gets
        // the 2xx it requires; without it axum's method router answers
        // 405, which no CDN-attached CORS header can rescue (the status
        // itself fails the preflight — issue #15). Genuinely
        // unsupported methods still get 405.
        .route(
            "/resize/{w}/{h}/{*file}",
            get(handle_resize).options(handle_preflight),
        )
        .route(
            "/{sig}/resize/{w}/{h}/{*file}",
            get(handle_signed_resize).options(handle_preflight),
        );
    // One fixed word per resize mode, ahead of the box. A word is not a
    // number, so these never take a URL the positional route accepts,
    // and the router prefers the static segment over `{w}`. A
    // `/resize/{mode}/...` parameter instead would read
    // /resize/300/200/a/b.jpg two ways. The mode is part of the signed
    // path, so a signature for /resize/300/300/x.jpg does not authorize
    // /resize/crop/300/300/x.jpg. matchit treats only `{}` as special,
    // so `crop:top` is one fixed word too.
    //
    // The router matches the raw path, but signatures are over the
    // decoded one, and encodeURIComponent turns `:` into `%3A`. So a
    // word with `:` also gets routes spelled with `%3A` and `%3a` (the
    // router does not fold hex case; curl does, so test with another
    // client), and every spelling hands the decoded word to the handler.
    for (word, mode) in MODE_WORDS {
        let encoded = ["%3A", "%3a"]
            .into_iter()
            .filter(|_| word.contains(':'))
            .map(|e| word.replace(':', e));
        for spelling in std::iter::once(word.to_string()).chain(encoded) {
            router = router
                .route(
                    &format!("/resize/{spelling}/{{w}}/{{h}}/{{*file}}"),
                    get(move |app, path, accept| {
                        handle_resize_mode(app, path, accept, mode, Some(word))
                    })
                    .options(handle_preflight),
                )
                .route(
                    &format!("/{{sig}}/resize/{spelling}/{{w}}/{{h}}/{{*file}}"),
                    get(move |app, path, accept| {
                        handle_signed_resize_mode(app, path, accept, mode, Some(word))
                    })
                    .options(handle_preflight),
                );
        }
    }
    if let Some(prefix) = app.options_prefix.as_deref() {
        eprintln!("oximg: options route enabled at {prefix}/{{options}}/{{file}}");
        router = router
            .route(
                &format!("{prefix}/{{options}}/{{*file}}"),
                get(handle_options).options(handle_preflight),
            )
            .route(
                &format!("/{{sig}}{prefix}/{{options}}/{{*file}}"),
                get(handle_signed_options).options(handle_preflight),
            );
    }
    // Off by default; the route sits outside the URL-signing scheme,
    // so expose it to the scrape network only. The counters themselves
    // are always maintained — a handful of relaxed atomics per request.
    // Trimmed, as startup validation trims: " 1" must not pass the
    // check and then leave the route unmounted.
    if std::env::var("OXIMG_METRICS").is_ok_and(|v| v.trim() == "1") {
        eprintln!("oximg: /metrics enabled");
        router = router.route("/metrics", get(handle_metrics));
    }
    let router = router.with_state(app);

    let bind: std::net::IpAddr = env_or("OXIMG_BIND", std::net::Ipv4Addr::UNSPECIFIED.into());
    let listener = tokio::net::TcpListener::bind((bind, port)).await?;
    // Install the signal handlers BEFORE announcing readiness: the
    // listening line is the "safe to manage this process" signal, and
    // a SIGTERM racing in after it must drain, never hit the default
    // disposition. (shutdown_signal() registers the OS handlers
    // synchronously; only the wait is deferred to the future.)
    let shutdown = shutdown_signal();
    // Report the *bound* port: PORT=0 asks the OS for a free one (the
    // test harness relies on this line to discover it).
    let bound = listener.local_addr()?.port();
    eprintln!(
        "oximg listening on :{bound} (images: {}, workers: {workers})",
        images_dir.display()
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await?;
    eprintln!("oximg: shutdown complete");
    Ok(())
}

/// Resolves when the process is asked to stop: SIGTERM (what `docker
/// stop`, Kubernetes, and Cloud Run send) or SIGINT (terminal ctrl-C).
/// axum then stops accepting connections, finishes in-flight requests,
/// and `serve` returns for a clean exit 0. No drain timeout of our own:
/// every orchestrator escalates to SIGKILL after its grace period
/// (docker stop and Cloud Run 10s, Kubernetes
/// terminationGracePeriodSeconds), which backstops a response that
/// never finishes.
/// Not an `async fn` on purpose: `signal()` registers the OS handlers
/// at the call, so callers can install them eagerly (before the
/// listening line invites an orchestrator to send signals) — an async
/// fn would defer installation to the first poll, leaving a window
/// where SIGTERM kills via the default disposition instead of
/// draining (observed as a CI-only test failure).
#[cfg(unix)]
fn shutdown_signal() -> impl std::future::Future<Output = ()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    async move {
        let name = tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
        };
        eprintln!("oximg: {name} received, draining in-flight requests");
    }
}

#[cfg(not(unix))]
fn shutdown_signal() -> impl std::future::Future<Output = ()> {
    async {
        tokio::signal::ctrl_c()
            .await
            .expect("install ctrl-C handler");
        eprintln!("oximg: ctrl-C received, draining in-flight requests");
    }
}

/// OXIMG_LOG: whether successes are logged too (failures always are).
/// One of the lenient exceptions to fail-closed startup (with
/// `OXIMG_PNG_EFFORT`, `OXIMG_AUTO_FORMAT` and `PRESET`): an unknown value warns and falls
/// back to `error` instead of refusing to boot. Verbosity cannot make
/// output wrong or weaken a guarantee, so a crash loop over a typo
/// would trade an outage for nothing (issue #8).
fn log_requests_from_env() -> bool {
    let Ok(raw) = std::env::var("OXIMG_LOG") else {
        return false;
    };
    log_requests(&raw).unwrap_or_else(|| {
        eprintln!(
            "oximg: warning: OXIMG_LOG={raw:?} is not one of error, warn, request, \
             info, debug, trace; logging failures only, as for \"error\""
        );
        false
    })
}

/// The RUST_LOG level names map onto the two modes, since they are
/// what a reader arrives typing: `warn` is failures only, like
/// `error`; `info` and below add the per-request success line, like
/// `request`. Case-insensitive, as RUST_LOG is; blank reads as unset.
fn log_requests(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "error" | "warn" => Some(false),
        "request" | "info" | "debug" | "trace" => Some(true),
        _ => None,
    }
}

/// OXIMG_OPTIONS_PREFIX: mount point for the Cloudflare Images-style
/// option route (issue #9). Unset = route absent, behavior unchanged.
/// Set-but-invalid is fatal, like every other startup setting: a
/// prefix that cannot mount must not silently serve positional-only.
fn options_prefix_from_env() -> Option<String> {
    let raw = std::env::var("OXIMG_OPTIONS_PREFIX").ok()?;
    let v = raw.trim().trim_end_matches('/').to_string();
    let fatal = |why: &str| -> ! {
        eprintln!("oximg: fatal: OXIMG_OPTIONS_PREFIX={raw:?} {why}");
        std::process::exit(2);
    };
    if v.is_empty() {
        return None;
    }
    if !v.starts_with('/') {
        fatal("must start with '/'");
    }
    if v.split('/').skip(1).any(|seg| {
        seg.is_empty() || seg.contains(['{', '}', '\\', '?', '#']) || seg == "." || seg == ".."
    }) {
        fatal("must be plain path segments");
    }
    // The fixed routes win over a colliding prefix in confusing ways —
    // refuse outright.
    for reserved in ["/health", "/metrics", "/resize"] {
        if v == reserved || v.starts_with(&format!("{reserved}/")) {
            fatal("collides with a built-in route");
        }
    }
    Some(v)
}

/// OXIMG_SOURCE_BASE_URL: scheme-dispatched source location.
/// http(s):// keeps the anonymous HTTP mode byte-for-byte; gs:// and
/// s3:// select the GCS and S3 modes (bucket + optional key prefix).
/// Anything else is fatal — a typo'd scheme must not silently fall
/// back to a mode that needs a public bucket (issue #11's exposure
/// trap in reverse).
fn source_mode_from_env() -> Option<SourceMode> {
    let raw = std::env::var("OXIMG_SOURCE_BASE_URL").ok()?;
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    let fatal = |why: &str| -> ! {
        eprintln!("oximg: fatal: OXIMG_SOURCE_BASE_URL={raw:?} {why}");
        std::process::exit(2);
    };
    // `bucket[/prefix]`. The two stores allow the same characters,
    // except that S3 has no `_` in bucket names.
    let bucket_and_prefix = |rest: &str, underscore: bool| {
        let rest = rest.trim_matches('/');
        let (bucket, prefix) = match rest.split_once('/') {
            Some((b, p)) => (b, Some(p.trim_matches('/'))),
            None => (rest, None),
        };
        if bucket.is_empty()
            || !bucket.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'.')
                    || (underscore && b == b'_')
            })
        {
            fatal("has an invalid bucket name");
        }
        (
            Arc::from(bucket),
            prefix.filter(|p| !p.is_empty()).map(Arc::from),
        )
    };
    if let Some(rest) = v.strip_prefix("gs://") {
        let (bucket, prefix) = bucket_and_prefix(rest, true);
        return Some(SourceMode::Gcs { bucket, prefix });
    }
    if let Some(rest) = v.strip_prefix("s3://") {
        let (bucket, prefix) = bucket_and_prefix(rest, false);
        return Some(SourceMode::S3 { bucket, prefix });
    }
    if v.starts_with("http://") || v.starts_with("https://") {
        return Some(SourceMode::Http(Arc::from(v.trim_end_matches('/'))));
    }
    fatal("must be http(s)://, gs:// or s3://");
}

/// OXIMG_AUTO_FORMAT: comma-separated output formats to negotiate from
/// the Accept header, in preference order (e.g. "avif,webp"). Unknown
/// or build-unavailable entries are skipped with a warning so one
/// config works across builds.
fn auto_format_from_env() -> Vec<ImageFormat> {
    let Ok(list) = std::env::var("OXIMG_AUTO_FORMAT") else {
        return Vec::new();
    };
    list.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter_map(|t| {
            let fmt = ImageFormat::from_token(t);
            match fmt {
                Some(ImageFormat::Avif) if cfg!(not(feature = "avif")) => {
                    eprintln!("oximg: OXIMG_AUTO_FORMAT: avif not enabled in this build; skipped");
                    None
                }
                Some(f) => Some(f),
                None => {
                    eprintln!("oximg: OXIMG_AUTO_FORMAT: unknown format {t:?}; skipped");
                    None
                }
            }
        })
        .collect()
}

/// The request's Accept value, cloned by itself so the hot path never
/// clones the whole header map.
struct AcceptHeader(Option<HeaderValue>);

impl<S: Send + Sync> FromRequestParts<S> for AcceptHeader {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(AcceptHeader(parts.headers.get(header::ACCEPT).cloned()))
    }
}

async fn handle_signed_resize(
    State(app): State<App>,
    Path((sig, w, h, file)): Path<(String, u32, u32, String)>,
    accept: AcceptHeader,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    handle_signed_resize_mode(
        State(app),
        Path((sig, w, h, file)),
        accept,
        ResizeMode::Inside,
        None,
    )
    .await
}

async fn handle_resize(
    State(app): State<App>,
    Path((w, h, file)): Path<(u32, u32, String)>,
    accept: AcceptHeader,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    handle_resize_mode(
        State(app),
        Path((w, h, file)),
        accept,
        ResizeMode::Inside,
        None,
    )
    .await
}

/// The options route (OXIMG_OPTIONS_PREFIX): Cloudflare Images-style
/// `{prefix}/width=750,quality=80/{file}`. The option list owns the
/// grammar — the filename is taken literally (no @fmt token), and the
/// parse happens before anything else so errors name the offending
/// key.
async fn handle_options(
    State(app): State<App>,
    Path((options, file)): Path<(String, String)>,
    accept: AcceptHeader,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if app.signing.is_some() {
        metrics::METRICS.record_request(403, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::FORBIDDEN, "signature required".into()));
    }
    serve_options(app, options, file, accept).await
}

async fn handle_signed_options(
    State(app): State<App>,
    Path((sig, options, file)): Path<(String, String, String)>,
    accept: AcceptHeader,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let Some(signing) = app.signing.as_ref() else {
        metrics::METRICS.record_request(404, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::NOT_FOUND, "signing not configured".into()));
    };
    // Same scheme as the positional route, not a second one: the
    // signed material is the decoded path, raw option order included
    // (normalization is a cache-key concern, not a signing one).
    let prefix = app.options_prefix.as_deref().unwrap_or_default();
    let path = format!("{prefix}/{options}/{file}");
    if !signing.verify(&sig, &path) {
        metrics::METRICS.record_request(403, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::FORBIDDEN, "invalid signature".into()));
    }
    serve_options(app, options, file, accept).await
}

async fn serve_options(
    app: App,
    options: String,
    file: String,
    accept: AcceptHeader,
) -> Result<Response, (StatusCode, String)> {
    let parsed = match options::parse(&options) {
        Ok(p) => p,
        Err(msg) => {
            metrics::METRICS.record_request(400, metrics::FormatLabel::Unresolved);
            return Err((StatusCode::BAD_REQUEST, msg));
        }
    };
    let prefix = app.options_prefix.as_deref().unwrap_or_default();
    let path = format!("{prefix}/{options}/{file}");
    let task = ResizeTask {
        w: parsed.width,
        h: parsed.height,
        mode: ResizeMode::Inside,
        word: None,
        file,
        quality: parsed.quality,
        spec: FormatSpec::Explicit(parsed.format),
        path,
    };
    serve_logged(app, task, accept).await
}

/// The source path is client input spanning multiple segments (already
/// percent-decoded by the extractor), and it flows into a filesystem
/// join or an upstream URL — so validate component-wise: every
/// `/`-separated component must be a plain name. Rejecting empty
/// components refuses absolute paths, `//` (which an upstream would
/// read as a protocol-relative authority), and trailing slashes;
/// rejecting `.`/`..` components refuses traversal in both the
/// filesystem and the URL sense (interior dots like `my..file.jpg` are
/// fine — the old substring check was coarser). `\`, `?`, `#`, and
/// control bytes have no place in a source name in any mode.
fn validate_source_path(file: &str) -> Result<(), (StatusCode, String)> {
    let bad_component = |c: &str| c.is_empty() || c == "." || c == "..";
    if file.contains(['\\', '?', '#'])
        || file.bytes().any(|b| b < 0x20 || b == 0x7f)
        || file.split('/').any(bad_component)
    {
        return Err((StatusCode::BAD_REQUEST, "invalid source path".into()));
    }
    Ok(())
}

/// CORS preflight on an image route. A preflight is the browser
/// asking permission to send a later GET, not an attempt to invoke
/// OPTIONS as a method, and it requires a 2xx — so 204 with `Allow` is
/// the answer to the question actually being asked (issue #15).
///
/// Deliberately not signature-checked, even on the signed routes: the
/// preflight reads nothing, processes nothing, and answers identically
/// for every path, so it leaks nothing either. Refusing it would only
/// stop the browser from ever sending the signed GET that *is*
/// checked. The CORS response headers themselves are not emitted here
/// — a fronting CDN or proxy owns that policy today.
async fn handle_preflight() -> impl IntoResponse {
    (
        StatusCode::NO_CONTENT,
        [(header::ALLOW, "GET, HEAD, OPTIONS")],
    )
}

/// Scrape endpoint (OXIMG_METRICS=1). Counters live in the static
/// registry; the gauges read live server state at scrape time.
async fn handle_metrics(State(app): State<App>) -> impl IntoResponse {
    let inflight = match app.inflight.lock() {
        Ok(g) => g.len(),
        Err(poisoned) => poisoned.into_inner().len(),
    };
    let body = metrics::METRICS.render(app.workers, app.cpu_slots.available_permits(), inflight);
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

/// Split a trailing imgproxy-style `@{fmt}` output-format token off the
/// filename. Only exact known tokens count — any other suffix is part
/// of the filename (`photo@2x.jpg` keeps working; a file literally
/// named `x.jpg@webp` becomes unreachable, a documented trade). "jxl"
/// is reserved so the future encoder slots in with a clear error today,
/// and "gif" so a decode-only format cannot be asked for as output.
/// Only the last path segment is considered: a `@` in a directory name
/// is never a token by design, not just because its "token" would
/// contain `/`.
fn split_format(file: &str) -> Result<(&str, Option<ImageFormat>), (StatusCode, String)> {
    let last_start = file.rfind('/').map_or(0, |i| i + 1);
    let Some((seg_base, token)) = file[last_start..].rsplit_once('@') else {
        return Ok((file, None));
    };
    if seg_base.is_empty() {
        return Ok((file, None));
    }
    let base = &file[..last_start + seg_base.len()];
    match ImageFormat::from_token(token) {
        Some(ImageFormat::Avif) if cfg!(not(feature = "avif")) => Err((
            StatusCode::BAD_REQUEST,
            "avif output is not enabled in this build".into(),
        )),
        Some(fmt) => Ok((base, Some(fmt))),
        None if ImageFormat::REFUSED_OUTPUT_TOKENS.contains(&token) => Err((
            StatusCode::BAD_REQUEST,
            match token {
                "jxl" => "jxl output is not supported in this build".into(),
                // Permanently: GIF decodes here and never encodes, so
                // `@gif` is a request that cannot be honored — better
                // said out loud than answered with WebP bytes under the
                // name the client picked.
                "gif" => "gif output is not supported (gif sources are decoded to webp)".into(),
                other => format!("{other} output is not supported"),
            },
        )),
        None => Ok((file, None)),
    }
}

/// First OXIMG_AUTO_FORMAT entry the Accept header names. Substring
/// match without q-value parsing — the imgproxy/imagor de-facto
/// standard, and allocation-free. With negotiation off (the default),
/// the header is never even scanned.
fn negotiate(auto: &[ImageFormat], accept: &AcceptHeader) -> Option<ImageFormat> {
    if auto.is_empty() {
        return None;
    }
    let accept = accept.0.as_ref()?.to_str().ok()?;
    auto.iter()
        .copied()
        .find(|f| accept.contains(f.content_type()))
}

/// How a route names its output format: the positional route carries
/// an optional `@fmt` suffix on the filename, the options route
/// pre-parses `format=` (where None means "negotiate, else source" —
/// same as a bare positional URL).
enum FormatSpec {
    FromSuffix,
    Explicit(Option<ImageFormat>),
}

/// One resize request after route-specific parsing — what the shared
/// serving path needs, whichever grammar produced it.
struct ResizeTask {
    w: u32,
    h: u32,
    mode: ResizeMode,
    /// The mode word as the URL spelled it; `None` with no word.
    word: Option<&'static str>,
    file: String,
    quality: Option<u8>,
    spec: FormatSpec,
    /// Display path for logs; on the signed routes this is also the
    /// string the signature was verified against.
    path: String,
}

const fn crop(x: Align, y: Align) -> ResizeMode {
    ResizeMode::Crop(CropAnchor::new(x, y))
}

/// The URL word for each resize mode other than the default.
/// `/resize/{word}/{w}/{h}/{file}` asks for that mode; a URL with no
/// word is [`ResizeMode::Inside`]. A crop anchor follows the mode
/// after `:`, in CSS's edge names. A corner is one spelling, vertical
/// first (`top-left`); CSS accepts both orders, and this list may add
/// the other one later. The centre has no word of its own: plain
/// `crop` is it, as plain `/resize/` is inside.
const MODE_WORDS: [(&str, ResizeMode); 10] = {
    use Align::{Center as C, End as E, Start as S};
    [
        ("crop", crop(C, C)),
        ("crop:top", crop(C, S)),
        ("crop:bottom", crop(C, E)),
        ("crop:left", crop(S, C)),
        ("crop:right", crop(E, C)),
        ("crop:top-left", crop(S, S)),
        ("crop:top-right", crop(E, S)),
        ("crop:bottom-left", crop(S, E)),
        ("crop:bottom-right", crop(E, E)),
        ("outside", ResizeMode::Outside),
    ]
};

/// The positional path for a request: the signed material on the signed
/// routes, and the display path in logs. It carries the word the URL
/// used, decoded, not one looked up from the mode, so that two words for
/// one mode (a later `crop:left-top`, say) each verify against what the
/// client signed.
fn positional_path(word: Option<&str>, w: u32, h: u32, file: &str) -> String {
    match word {
        Some(word) => format!("/resize/{word}/{w}/{h}/{file}"),
        None => format!("/resize/{w}/{h}/{file}"),
    }
}

async fn handle_signed_resize_mode(
    State(app): State<App>,
    Path((sig, w, h, file)): Path<(String, u32, u32, String)>,
    accept: AcceptHeader,
    mode: ResizeMode,
    word: Option<&'static str>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let Some(signing) = app.signing.as_ref() else {
        metrics::METRICS.record_request(404, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::NOT_FOUND, "signing not configured".into()));
    };
    // Signed material is the raw file capture, so an explicit @fmt token
    // is covered by the signature: photo.jpg's signature does not
    // authorize photo.jpg@avif and its heavier encode. The capture spans
    // path separators; the canonical form clients must sign is the
    // percent-DECODED multi-segment path. The mode word is part of it.
    if !signing.verify(&sig, &positional_path(word, w, h, &file)) {
        metrics::METRICS.record_request(403, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::FORBIDDEN, "invalid signature".into()));
    }
    serve_resize(app, mode, word, w, h, file, accept).await
}

async fn handle_resize_mode(
    State(app): State<App>,
    Path((w, h, file)): Path<(u32, u32, String)>,
    accept: AcceptHeader,
    mode: ResizeMode,
    word: Option<&'static str>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if app.signing.is_some() {
        metrics::METRICS.record_request(403, metrics::FormatLabel::Unresolved);
        return Err((StatusCode::FORBIDDEN, "signature required".into()));
    }
    serve_resize(app, mode, word, w, h, file, accept).await
}

/// The positional route: /resize/[{mode}/]{w}/{h}/{file}. Thin adapter
/// over the shared serving path.
async fn serve_resize(
    app: App,
    mode: ResizeMode,
    word: Option<&'static str>,
    w: u32,
    h: u32,
    file: String,
    accept: AcceptHeader,
) -> Result<Response, (StatusCode, String)> {
    let path = positional_path(word, w, h, &file);
    let task = ResizeTask {
        w,
        h,
        mode,
        word,
        file,
        quality: None,
        spec: FormatSpec::FromSuffix,
        path,
    };
    serve_logged(app, task, accept).await
}

/// Logging wrapper shared by every serving route: one structured
/// stderr line per failure (always) or per request (OXIMG_LOG=request),
/// with a process-unique id so concurrent requests interleave legibly;
/// also the single place requests are counted into metrics.
async fn serve_logged(
    app: App,
    task: ResizeTask,
    accept: AcceptHeader,
) -> Result<Response, (StatusCode, String)> {
    static REQ_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let req = REQ_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let log_requests = app.log_requests;
    let t0 = std::time::Instant::now();
    let path = task.path.clone();
    let mut fmt = metrics::FormatLabel::Unresolved;
    let result = serve_resize_inner(app, task, accept, &mut fmt).await;
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    match &result {
        Err((status, msg)) => {
            metrics::METRICS.record_request(status.as_u16(), fmt);
            eprintln!("oximg: req={req} status={status} ms={ms:.1} path={path:?} err={msg:?}");
        }
        Ok(_) => {
            metrics::METRICS.record_request(200, fmt);
            if log_requests {
                eprintln!("oximg: req={req} status=200 ms={ms:.1} path={path:?}");
            }
        }
    }
    result
}

async fn serve_resize_inner(
    app: App,
    task: ResizeTask,
    accept: AcceptHeader,
    fmt: &mut metrics::FormatLabel,
) -> Result<Response, (StatusCode, String)> {
    let ResizeTask {
        w,
        h,
        mode,
        word,
        file,
        quality,
        spec,
        path: _,
    } = task;
    // 0 on one axis means "unconstrained": /resize/750/0/... is
    // width-only (height follows the aspect ratio), the reverse is
    // height-only. This replaces the sentinel-height workaround
    // (h=8192), which silently narrowed sources taller than the
    // sentinel's aspect ratio — corrupting srcset width descriptors.
    // Both axes zero stays an error: "no constraint at all" is not a
    // resize request. (The options route's parser enforces its own
    // grammar first; this check is the single source of truth either
    // way.)
    if (w == 0 && h == 0) || w > 8192 || h > 8192 {
        return Err((StatusCode::BAD_REQUEST, "invalid dimensions".into()));
    }
    // A mode is a shape, and a free axis leaves no shape to cover. The
    // library refuses it too; checking here names the word in the URL
    // and answers before a remote source is fetched.
    if let Some(word) = word
        && (w == 0 || h == 0)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("{word} needs both width and height"),
        ));
    }
    validate_source_path(&file)?;
    // The @fmt suffix belongs to the positional route's grammar only:
    // on the options route `format=` owns the choice and the filename
    // is taken literally (a Cloudflare-style URL never carries tokens).
    let (file, explicit) = match spec {
        FormatSpec::FromSuffix => {
            let (base, explicit) = split_format(&file)?;
            // base is always a prefix of file, so truncating in place
            // moves the already-owned String into the key — no
            // allocation on the bare-URL path (which strips nothing).
            let base_len = base.len();
            let mut file = file;
            file.truncate(base_len);
            (file, explicit)
        }
        FormatSpec::Explicit(explicit) => (file, explicit),
    };
    // Precedence: explicit @fmt / format= > Accept negotiation >
    // source format.
    let target = explicit.or_else(|| negotiate(&app.auto_format, &accept));
    *fmt = metrics::FormatLabel::Resolved(target);
    let vary_accept = !app.auto_format.is_empty();

    let (out, content_type) = singleflight(&app, (w, h, mode, file, target, quality)).await?;
    let headers = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, "public, max-age=31536000"),
    ];
    // Vary is config-static — emitted on every 200 whenever negotiation
    // is enabled, including explicit-@fmt and non-negotiated outcomes.
    // Outcome-conditional Vary poisons CDN caches under the 1-year
    // max-age (a served no-Vary response is cached for all Accepts).
    if vary_accept {
        Ok((headers, [(header::VARY, "Accept")], out).into_response())
    } else {
        Ok((headers, out).into_response())
    }
}

/// Removes the in-flight map entry when dropped, so a cancelled leader
/// (client disconnect drops the handler future mid-await) can never leave
/// a stale entry that would strand followers.
struct FlightGuard {
    map: Arc<FlightMap>,
    key: FlightKey,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        // A poisoned lock only means another request panicked while
        // holding it; the map itself (URL -> leader slot) stays
        // structurally sound, so clean up rather than panicking inside
        // a Drop — which during unwind would abort the whole process.
        let mut map = match self.map.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        map.remove(&self.key);
    }
}

/// Process the request, coalescing concurrent duplicates: the first caller
/// (leader) runs the pipeline; followers await its watch channel and share
/// the resulting `Bytes` (O(1) clone). If a leader dies without publishing
/// (panic/cancel), the channel closes and followers retry for leadership.
async fn singleflight(app: &App, key: FlightKey) -> FlightResult {
    for _ in 0..3 {
        let leader_tx = {
            let mut map = match app.inflight.lock() {
                Ok(g) => g,
                // See FlightGuard::drop: the map survives a poisoning
                // panic intact; refusing every future request over one
                // is strictly worse.
                Err(poisoned) => poisoned.into_inner(),
            };
            match map.get(&key) {
                Some(rx) => Err(rx.clone()),
                None => {
                    let (tx, rx) = watch::channel(None);
                    map.insert(key.clone(), rx);
                    Ok(tx)
                }
            }
        };
        match leader_tx {
            Ok(tx) => {
                metrics::METRICS.record_leader();
                let guard = FlightGuard {
                    map: Arc::clone(&app.inflight),
                    key: key.clone(),
                };
                let result = process_one(app, &key).await;
                // Remove the entry before publishing so late arrivals start
                // fresh instead of reading a stale channel.
                drop(guard);
                tx.send_replace(Some(result.clone()));
                return result;
            }
            Err(mut rx) => {
                // Counted on entry: a follower whose leader dies re-runs
                // the outer loop and may count again — leader-death is
                // the rare path, and the hit-rate reading is unaffected.
                metrics::METRICS.record_follower();
                loop {
                    if let Some(result) = rx.borrow_and_update().as_ref() {
                        return result.clone();
                    }
                    if rx.changed().await.is_err() {
                        break; // leader died before publishing; retry for leadership
                    }
                }
            }
        }
    }
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "request coalescing failed repeatedly".into(),
    ))
}

/// Re-encode the (extractor-decoded) source path for the upstream URL.
/// Bytes outside RFC 3986 pchar are percent-encoded and `/` is kept as
/// the separator — so the origin sees exactly the segments the client
/// addressed. Crucially `%` itself is encoded: the upstream applies its
/// own decode, and a raw pass-through would let a double-encoded
/// `%252e%252e` arrive there as `..` (a traversal the component checks
/// on the decoded form cannot see).
fn encode_upstream_path(file: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(file.len());
    for &b in file.as_bytes() {
        let pchar = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if pchar {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xf) as usize] as char);
        }
    }
    out
}

/// Defense in depth for the filesystem mode: component validation
/// already makes the joined path lexically inescapable, so this only
/// fires when a symlink inside IMAGES_DIR points outside it — refused
/// as 404 (indistinguishable from absent, revealing nothing). A path
/// that fails to resolve falls through to the pipeline, whose open()
/// classifies it (404/500) with a proper context chain.
fn verify_within_root(
    root: &std::path::Path,
    path: &std::path::Path,
) -> Result<(), (StatusCode, String)> {
    let (Ok(resolved), Ok(root)) = (path.canonicalize(), root.canonicalize()) else {
        return Ok(());
    };
    if resolved.starts_with(&root) {
        Ok(())
    } else {
        Err((StatusCode::NOT_FOUND, "image not found".into()))
    }
}

async fn process_one(app: &App, key: &FlightKey) -> FlightResult {
    let (w, h, mode, file, output, quality) = key;
    let path = app.images_dir.join(file);

    // Resolve the fetch target before anything blocks: the URL for
    // the HTTP mode, the encoded (prefixed) key for the GCS and S3
    // modes.
    enum Fetch {
        Url(String),
        Gcs { bucket: String, key: String },
        S3 { bucket: String, key: String },
        Local,
    }
    let object_key = |prefix: &Option<Arc<str>>| match prefix {
        Some(p) => encode_upstream_path(&format!("{p}/{file}")),
        None => encode_upstream_path(file),
    };
    let fetch = match &app.source {
        Some(SourceMode::Http(base)) => {
            Fetch::Url(format!("{base}/{}", encode_upstream_path(file)))
        }
        Some(SourceMode::Gcs { bucket, prefix }) => Fetch::Gcs {
            bucket: bucket.to_string(),
            key: object_key(prefix),
        },
        Some(SourceMode::S3 { bucket, prefix }) => Fetch::S3 {
            bucket: bucket.to_string(),
            key: object_key(prefix),
        },
        None => Fetch::Local,
    };

    // Remote sources are downloaded whole — bounded by
    // OXIMG_MAX_SOURCE_BYTES — *before* a CPU permit is taken (issue
    // #22): held across the round trip, a permit idles its core for
    // the whole fetch, measured at ~50% of the permit's hold time in
    // production (issue #20). Fetch concurrency has its own bound
    // (fetch_slots); the timer starts before the slot acquire so
    // waiting for a slot shows up in the fetch phase instead of
    // nowhere.
    let buffered: Option<Vec<u8>> = match fetch {
        Fetch::Local => None,
        remote => {
            let t_fetch = std::time::Instant::now();
            // Held across the await: the bound is on buffers in
            // flight, not merely on requests admitted. A client that
            // disconnects mid-fetch cancels the future and releases
            // the slot with it.
            let _slot = app
                .fetch_slots
                .clone()
                .acquire_owned()
                .await
                .expect("semaphore closed");
            // Awaited directly: a fetch is pure I/O on the async
            // client and occupies no thread while it waits (it used
            // to burn a blocking-pool thread per download).
            let fetched = match remote {
                Fetch::Url(url) => pipeline::fetch_url_async(&url).await,
                Fetch::Gcs { bucket, key } => pipeline::fetch_gcs_async(&bucket, &key).await,
                Fetch::S3 { bucket, key } => pipeline::fetch_s3_async(&bucket, &key).await,
                Fetch::Local => unreachable!("local sources are not fetched"),
            };
            metrics::METRICS.observe_fetch(t_fetch.elapsed().as_secs_f64());
            // Fetch-outcome accounting happens here, where the fetch
            // ends: kinds that indict the origin count as their own
            // outcomes, anything else (a post-fetch decode failure
            // never reaches this match; an over-cap 413 is not origin
            // ill-health) counts "ok" — the same totals as when the
            // fetch lived inside the pipeline call.
            match &fetched {
                Ok(_) => metrics::METRICS.record_upstream("ok"),
                Err(e) => metrics::METRICS.record_upstream(upstream_outcome(e.kind())),
            }
            Some(fetched.map_err(|e| error_response(&e, file))?)
        }
    };

    // CPU concurrency cap = core count; queueing happens here instead of
    // flooding the blocking pool. The wait is the queue-phase
    // observation: rising queue wait under flat processing time is the
    // "needs more CPU" signature, and nothing outside the process can
    // measure it.
    let t_queue = std::time::Instant::now();
    let permit = app
        .cpu_slots
        .clone()
        .acquire_owned()
        .await
        .expect("semaphore closed");
    metrics::METRICS.observe_queue(t_queue.elapsed().as_secs_f64());

    // URL 0 = unconstrained axis; the library spelling for that is
    // u32::MAX (Params::default's "no downscale bound"). The output
    // stays bounded by the source's own dimensions (the pipeline never
    // enlarges) and by the decode-time pixel caps.
    let unbounded = |d: u32| if d == 0 { u32::MAX } else { d };
    let mut params = pipeline::Params {
        max_width: unbounded(*w),
        max_height: unbounded(*h),
        quality: app.quality,
        encoder: app.encoder,
        // The resize stage may briefly fan out into row bands without
        // taking semaphore slots — resize is only ~1/4 of request time, so
        // average oversubscription stays <30% in exchange for lower
        // light-load latency.
        parallel: app.resize_threads,
        output: *output,
        resize_mode: *mode,
        // Override fields stay None: the server's knobs are the
        // process-global OXIMG_* environment, validated at startup —
        // except a per-request quality below.
        ..Default::default()
    };
    // Per-request quality (the options route's quality=N) steers the
    // encoder of whatever format the output resolves to — the format
    // may be unknown until the source is sniffed, so set every
    // format's knob; the one that runs picks it up. PNG output is
    // lossless and has no quality knob to steer (documented).
    if let Some(q) = quality {
        params.quality = f32::from(*q);
        params.webp_quality = Some(f32::from(*q));
        #[cfg(feature = "avif")]
        {
            params.avif_quality = Some(*q);
        }
    }
    let images_root = Arc::clone(&app.images_dir);
    let t_process = std::time::Instant::now();
    // The explicit return type pins `?`'s error to (StatusCode, String)
    // — a dependency's blanket From impls otherwise make the inference
    // ambiguous here.
    type Processed = Result<(Vec<u8>, ImageFormat), pipeline::Error>;
    /// What comes back out of the blocking task: the pipeline result
    /// plus the per-thread observation only that thread could read —
    /// the decoded-bytes report (the caller supplies the filename).
    type Outcome = (Processed, Option<String>);
    let out = tokio::task::spawn_blocking(move || -> Result<Outcome, (StatusCode, String)> {
        let _permit = permit; // hold the CPU slot for the whole processing
        let processed = match &buffered {
            // Remote sources arrive pre-fetched (issue #22): the permit
            // pays for decode + encode only. The buffer is counted in
            // the decoded-bytes estimate by the pipeline.
            Some(bytes) => pipeline::process(bytes, &params),
            // Local sources keep the streaming decode: never buffered
            // whole on the heap (saves concurrency x file-size for
            // large sources under load), and the page cache serves the
            // sequential read.
            None => {
                verify_within_root(&images_root, &path)?;
                pipeline::process_path(&path, &params)
            }
        };
        Ok((processed, pipeline::decode_report_above_threshold()))
    })
    .await
    .map_err(|e| {
        eprintln!("oximg: error status=500 file={file:?} panic={e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "image processing failed".to_string(),
        )
    })?
    .map(|(processed, report)| {
        metrics::METRICS.observe_process(t_process.elapsed().as_secs_f64());
        // Report-without-refusing (issue #19): the cap can only ever
        // name what it *rejects*, so a deployment learning its corpus
        // needs expensive requests named while they are still served.
        // Only on success — a rejection already names itself, with the
        // limit clause attached. The filename lives here, not in the
        // pipeline, which is why the report travels back out of the
        // blocking task rather than being logged where it is computed.
        if processed.is_ok()
            && let Some(report) = report
        {
            eprintln!("oximg: decoded-bytes file={file:?} {report}");
        }
        processed
    })?
    .map_err(|e| error_response(&e, file))?;

    let (bytes, format) = out;
    Ok((Bytes::from(bytes), format.content_type()))
}

/// The upstream-outcome label for a failed fetch. Kinds that indict
/// the origin count as their own outcomes; anything else (an over-cap
/// 413, say) means the origin itself answered honestly — keeping those
/// out of "error" is what lets the series answer "is the origin
/// actually unwell" (issue #13).
fn upstream_outcome(kind: pipeline::ErrorKind) -> &'static str {
    use pipeline::ErrorKind;
    match kind {
        ErrorKind::SourceNotFound => "not_found",
        ErrorKind::UpstreamTimeout => "timeout",
        // An impossible key is not upstream ill-health.
        ErrorKind::SourceRejected => "rejected",
        ErrorKind::Upstream => "error",
        _ => "ok",
    }
}

/// The pipeline classifies its own failures (pipeline::ErrorKind);
/// this match only assigns statuses. Faults on our side (unreadable
/// source, upstream, internal) answer with generic bodies — the
/// detail (full context chain, {e:#}) goes to stderr, where an
/// operator can see it, instead of to the client. Undecodable client
/// input returns its top-level message, which is safe and useful.
/// One function for both failure sites — the off-permit fetch and the
/// permit-held processing — so the status contract cannot drift
/// between them.
fn error_response(e: &pipeline::Error, file: &str) -> (StatusCode, String) {
    use pipeline::ErrorKind;
    match e.kind() {
        ErrorKind::SourceNotFound => (StatusCode::NOT_FOUND, "image not found".to_string()),
        // The requester asked for something no origin can serve.
        // 400 keeps it out of the 5xx rate an operator watches and
        // out of the retry/failover paths a CDN reserves for
        // origin failure.
        ErrorKind::SourceRejected => (
            StatusCode::BAD_REQUEST,
            "source key rejected by the origin".to_string(),
        ),
        ErrorKind::SourceTooLarge => {
            // The body stays generic across all three source caps —
            // it would otherwise hand a client the configured limit
            // values — so the chain, which names *which* limit and
            // the figure, has to reach the log. Without this an
            // operator sees one sentence and cannot tell
            // MAX_SOURCE_BYTES from MAX_SRC_PIXELS from
            // MAX_DECODED_BYTES (issue #17 follow-up).
            eprintln!("oximg: error status=413 file={file:?} err={e:#}");
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "source image exceeds the configured size limit".to_string(),
            )
        }
        ErrorKind::SourceUnreadable => {
            eprintln!("oximg: error status=500 file={file:?} err={e:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "source could not be read".to_string(),
            )
        }
        ErrorKind::Upstream => {
            eprintln!("oximg: error status=502 file={file:?} err={e:#}");
            (
                StatusCode::BAD_GATEWAY,
                "upstream image fetch failed".to_string(),
            )
        }
        ErrorKind::UpstreamTimeout => {
            eprintln!("oximg: error status=504 file={file:?} err={e:#}");
            (
                StatusCode::GATEWAY_TIMEOUT,
                "upstream image fetch timed out".to_string(),
            )
        }
        ErrorKind::Internal => {
            eprintln!("oximg: error status=500 file={file:?} err={e:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal image-processing error".to_string(),
            )
        }
        ErrorKind::Undecodable => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()),
        // The routes refuse these requests before the pipeline runs.
        ErrorKind::InvalidParams => (StatusCode::BAD_REQUEST, e.to_string()),
        // ErrorKind is #[non_exhaustive] (the binary is a consumer
        // of the library crate like any embedder): treat kinds this
        // binary predates as internal faults — log, generic body.
        _ => {
            eprintln!("oximg: error status=500 file={file:?} err={e:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal image-processing error".to_string(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both gems list the crop anchors for `anchor:` (Ruby spells "_"
    /// where the route spells "-"). An anchor added here and not there
    /// would be refused by the gems; one dropped here would make the
    /// gems build URLs the server answers with 400.
    #[test]
    fn gem_anchors_match_the_route() {
        let route: Vec<String> = MODE_WORDS
            .iter()
            .filter_map(|(word, _)| word.strip_prefix("crop:"))
            .map(|a| a.replace('-', "_"))
            .collect();
        assert_eq!(route.len(), 8);
        for (gem, open) in [
            (
                include_str!("../rubygem/oximg/lib/oximg.rb"),
                "ANCHORS = %i[",
            ),
            (
                include_str!("../rubygem/oximg-rails/lib/oximg/server/url_builder.rb"),
                "ANCHORS = %w[",
            ),
        ] {
            let start = gem.find(open).expect("ANCHORS in the gem") + open.len();
            let end = start + gem[start..].find(']').unwrap();
            let listed: Vec<&str> = gem[start..end].split_whitespace().collect();
            assert_eq!(listed, route, "{open}");
        }
    }

    /// Issue #8: the conventional level names select a mode instead of
    /// failing startup; anything else is `None`, which the caller turns
    /// into a warning and the `error` default.
    #[test]
    fn log_levels_accept_rust_log_names() {
        for v in ["error", "warn", "WARN", " Error ", ""] {
            assert_eq!(log_requests(v), Some(false), "{v:?}");
        }
        for v in ["request", "info", "INFO", "debug", "trace", " info\n"] {
            assert_eq!(log_requests(v), Some(true), "{v:?}");
        }
        for v in ["verbose", "off", "1", "requests"] {
            assert_eq!(log_requests(v), None, "{v:?}");
        }
    }

    #[test]
    fn base64url_decodes_known_vectors() {
        assert_eq!(
            base64url_decode("aGVsbG8").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(
            base64url_decode("aGVsbG8=").as_deref(),
            Some(b"hello".as_slice())
        );
        // '-' and '_' are the URL-safe substitutions for '+' and '/'
        assert_eq!(
            base64url_decode("-_8").as_deref(),
            Some([0xfb, 0xff].as_slice())
        );
        assert_eq!(base64url_decode("bad!"), None);
    }

    fn test_signing() -> Signing {
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        Signing {
            key: hex(&"deadbeef".repeat(8)),
            salt: hex(&"cafebabe".repeat(8)),
        }
    }

    /// Every from_values state: signing on, off, and — the security
    /// property — fail-closed on anything set but undecodable.
    #[test]
    fn signing_config_fails_closed() {
        // both valid → on
        assert!(
            Signing::from_values(Some("deadbeef"), Some("cafebabe"))
                .unwrap()
                .is_some()
        );
        // both unset (or set-but-empty/whitespace) → off
        assert!(Signing::from_values(None, None).unwrap().is_none());
        assert!(
            Signing::from_values(Some(""), Some("  "))
                .unwrap()
                .is_none()
        );
        // undecodable values must be fatal, not silently unsigned
        assert!(Signing::from_values(Some("xyz!"), Some("cafebabe")).is_err());
        assert!(Signing::from_values(Some("abc"), Some("cafebabe")).is_err()); // odd length
        assert!(Signing::from_values(Some("xyz!"), Some("also-bad")).is_err());
        // half-configured is fatal too
        assert!(Signing::from_values(Some("deadbeef"), None).is_err());
        assert!(Signing::from_values(None, Some("cafebabe")).is_err());
    }

    #[test]
    fn signature_verifies_precomputed_vector() {
        // vector computed independently with python hmac/hashlib
        let sig = "lrio_2A_EDYOogJybA7hm-AfXAr5YhjYhXwJ7_K93-U";
        assert!(test_signing().verify(sig, "/resize/100/100/x.jpg"));
    }

    #[test]
    fn split_format_token_grammar() {
        // plain names pass through untouched
        assert_eq!(split_format("photo.jpg"), Ok(("photo.jpg", None)));
        // '@' suffixes that aren't format tokens stay part of the filename
        assert_eq!(split_format("photo@2x.jpg"), Ok(("photo@2x.jpg", None)));
        assert_eq!(
            split_format("photo.jpg@bogus"),
            Ok(("photo.jpg@bogus", None))
        );
        assert_eq!(split_format("@webp"), Ok(("@webp", None)));
        // known tokens strip and resolve (avif is cfg-gated below)
        for &(token, fmt) in ImageFormat::OUTPUT_TOKENS {
            if token == "avif" {
                continue;
            }
            assert_eq!(
                split_format(&format!("photo.png@{token}")),
                Ok(("photo.png", Some(fmt))),
                "@{token}"
            );
        }
        // reserved: jxl errors clearly instead of 404ing as a filename,
        // and gif does the same permanently (it decodes, never encodes)
        for token in ImageFormat::REFUSED_OUTPUT_TOKENS {
            assert_eq!(
                split_format(&format!("photo.jpg@{token}")).unwrap_err().0,
                StatusCode::BAD_REQUEST,
                "@{token}"
            );
        }
        #[cfg(feature = "avif")]
        assert_eq!(
            split_format("photo.jpg@avif"),
            Ok(("photo.jpg", Some(ImageFormat::Avif)))
        );
        #[cfg(not(feature = "avif"))]
        assert_eq!(
            split_format("photo.jpg@avif").unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    /// The full accept/reject table for multi-segment source paths: what
    /// nesting lets in, and every escape the wider capture must not.
    #[test]
    fn source_path_validation_table() {
        let ok = |p: &str| validate_source_path(p).is_ok();
        // plain and nested names pass
        assert!(ok("photo.jpg"));
        assert!(ok("albums/2026/photo.jpg"));
        assert!(ok("attachment/public_image/uuid-1/uuid-2.png"));
        // interior dots are legitimate names, not traversal (the old
        // substring check rejected these)
        assert!(ok("my..file.jpg"));
        assert!(ok("dir.d/...jpg"));
        // '@' in a directory name is fine (token handling is separate)
        assert!(ok("ver@2/photo.jpg"));
        // traversal components, in any position
        assert!(!ok(".."));
        assert!(!ok("../secret.jpg"));
        assert!(!ok("a/../secret.jpg"));
        assert!(!ok("a/b/.."));
        assert!(!ok("./a.jpg"));
        assert!(!ok("a/./b.jpg"));
        // empty components: absolute paths, '//' (a protocol-relative
        // authority once joined onto a base URL), trailing slash
        assert!(!ok("/etc/passwd"));
        assert!(!ok("a//b.jpg"));
        assert!(!ok("a/b/"));
        // rejected bytes anywhere
        assert!(!ok("a\\b.jpg"));
        assert!(!ok("a/b?.jpg"));
        assert!(!ok("a/b#.jpg"));
        assert!(!ok("a/b\x00.jpg"));
        assert!(!ok("a/b\x7f.jpg"));
    }

    /// The upstream URL re-encode: typical names pass through
    /// byte-identical, everything outside pchar is escaped, and '%' is
    /// escaped so the origin's own decode cannot manufacture characters
    /// the validation never saw (double-decode traversal).
    #[test]
    fn upstream_path_encoding() {
        assert_eq!(encode_upstream_path("photo.jpg"), "photo.jpg");
        assert_eq!(
            encode_upstream_path("albums/2026/photo@2x.jpg"),
            "albums/2026/photo@2x.jpg"
        );
        assert_eq!(encode_upstream_path("a b.jpg"), "a%20b.jpg");
        assert_eq!(encode_upstream_path("a%2e%2e/x.jpg"), "a%252e%252e/x.jpg");
        // non-ASCII goes out as encoded UTF-8 bytes
        assert_eq!(encode_upstream_path("café.jpg"), "caf%C3%A9.jpg");
    }

    /// @fmt tokens live on the last segment only; directory names with
    /// '@' never participate.
    #[test]
    fn split_format_on_nested_paths() {
        assert_eq!(
            split_format("a/b/photo.png@webp"),
            Ok(("a/b/photo.png", Some(ImageFormat::Webp)))
        );
        assert_eq!(
            split_format("ver@2/photo.jpg"),
            Ok(("ver@2/photo.jpg", None))
        );
        assert_eq!(
            split_format("ver@webp/photo.jpg"),
            Ok(("ver@webp/photo.jpg", None))
        );
        // '@token' with an empty base in the last segment is a filename
        assert_eq!(split_format("dir/@webp"), Ok(("dir/@webp", None)));
        #[cfg(feature = "avif")]
        assert_eq!(
            split_format("a/b/photo.jpg@avif"),
            Ok(("a/b/photo.jpg", Some(ImageFormat::Avif)))
        );
        #[cfg(not(feature = "avif"))]
        assert_eq!(
            split_format("a/b/photo.jpg@avif").unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn negotiate_picks_first_acceptable() {
        let auto = [ImageFormat::Avif, ImageFormat::Webp];
        let accept = |v: &str| AcceptHeader(Some(HeaderValue::from_str(v).unwrap()));
        assert_eq!(
            negotiate(&auto, &accept("image/avif,image/webp,*/*")),
            Some(ImageFormat::Avif)
        );
        assert_eq!(
            negotiate(&auto, &accept("image/webp,*/*")),
            Some(ImageFormat::Webp)
        );
        assert_eq!(negotiate(&auto, &accept("image/apng,*/*")), None);
        assert_eq!(negotiate(&auto, &AcceptHeader(None)), None);
        assert_eq!(negotiate(&[], &accept("image/webp")), None);
    }

    #[test]
    fn signature_rejects_wrong_path_and_garbage() {
        let s = test_signing();
        let sig = "lrio_2A_EDYOogJybA7hm-AfXAr5YhjYhXwJ7_K93-U";
        assert!(!s.verify(sig, "/resize/100/101/x.jpg"));
        assert!(!s.verify("AAAA", "/resize/100/100/x.jpg"));
        assert!(!s.verify("!!!not-base64!!!", "/resize/100/100/x.jpg"));
        assert!(!s.verify("", "/resize/100/100/x.jpg"));
    }
}
