//! One-shot subcommands (`oximg resize`, `oximg strip`, `oximg probe`): the same
//! pipeline as the server, without the HTTP layer. Argument handling
//! stays dependency-free, like the server's flag handling in main.rs.
//!
//! Encode knobs that are env-configured on the server
//! (OXIMG_WEBP_QUALITY, OXIMG_PNG_EFFORT, ...) apply to CLI encodes
//! the same way, and are validated fail-closed at startup like the
//! server does — a typo'd knob must not silently encode at a default.
//! The exception is shared too: an unknown OXIMG_PNG_EFFORT warns
//! and encodes as if unset, since effort never changes what is made.

use anyhow::Context;
use oximg::pipeline::{self, CropAnchor, Encoder, ImageFormat, Params, ResizeMode};

pub fn print_help() {
    println!(
        "oximg {}\n\n\
         High-performance image compression: HTTP server and one-shot CLI.\n\n\
         Usage:\n  \
           oximg [serve]\n          \
             Run the HTTP resize server (the default). All server\n          \
             configuration is via environment variables (PORT, IMAGES_DIR,\n          \
             OXIMG_*); see the README.\n  \
           oximg resize <in> <max_w> <max_h> <out> [options]\n          \
             Fit one image within <max_w> x <max_h> (never enlarges) and\n          \
             re-encode it. 0 leaves an axis unconstrained: `750 0` is\n          \
             width-only, `0 0` re-encodes at the source's own size.\n          \
             Output format: --format, else the <out> file\n          \
             extension, else the source's own format (GIF sources,\n          \
             which have no encoder here, become WebP).\n          \
             -q, --quality N    JPEG quality, 1-100 (default 80)\n          \
             -f, --format FMT   {}\n          \
             --preset P         jpegli (default) | fast | small\n          \
             --icc keep|strip   Embedded colour profile (default keep,\n                             \
                                or OXIMG_ICC)\n          \
             --no-auto-rotate   Keep the stored orientation instead of\n                             \
                                applying EXIF/irot (--auto-rotate forces\n                             \
                                it on; default OXIMG_AUTO_ROTATE, else on)\n          \
             --crop             Cover the box and crop the centre to\n                             \
                                its shape, instead of fitting inside it.\n                             \
                                Never enlarges: a smaller source is only\n                             \
                                cropped to the box's shape. Needs both\n                             \
                                axes: a 0 axis is a usage error\n          \
             --crop=ANCHOR      As --crop, keeping another part: top,\n                             \
                                bottom, left, right, top-left, top-right,\n                             \
                                bottom-left or bottom-right\n          \
             --outside          Cover the box and keep the whole image:\n                             \
                                one side matches the box, the other is\n                             \
                                longer, up to 8192 px. Never enlarges.\n                             \
                                Needs both axes, as --crop\n  \
           oximg strip <in> <out> [--icc keep|strip] [--auto-rotate] [--json]\n          \
             Remove EXIF (GPS, camera, timestamps), XMP, IPTC, comments\n          \
             and other non-rendering metadata from a JPEG, PNG or WebP\n          \
             without re-encoding: the image data is copied byte for\n          \
             byte. A rotated photo keeps only its EXIF orientation.\n          \
             --icc keep|strip   Embedded colour profile (default keep,\n                             \
                                or OXIMG_ICC). A CMYK JPEG's profile\n                             \
                                is never dropped.\n          \
             --auto-rotate      Turn a rotated JPEG upright losslessly\n                             \
                                (DCT blocks moved, no re-encode) and\n                             \
                                drop its orientation. Kept as without it\n                             \
                                when an edge is not whole 8/16 px blocks,\n                             \
                                and for PNG and WebP.\n          \
             --json             Print the outcome as one JSON object on\n                             \
                                stdout: bytes, content_type, removed,\n                             \
                                orientation, rotated, not_rotated\n                             \
                                {{code, message}} (see docs/features)\n  \
           oximg probe <file> [--json]\n          \
             Print the format and stored dimensions (header-only, no\n          \
             pixel decode), plus frame count, duration and loop count\n          \
             when the source is animated.\n          \
             --json             Print one JSON object on stdout instead:\n                             \
                                content_type, width, height,\n                             \
                                stored_pixels, orientation,\n                             \
                                display_width, display_height, animation\n                             \
                                {{frames, duration_ms, loop_count,\n                             \
                                decode_work}} or null, complete (see\n                             \
                                docs/features)\n  \
           oximg --version | --help",
        env!("CARGO_PKG_VERSION"),
        ImageFormat::output_token_hint().replace('|', " | "),
    );
}

fn usage_error(msg: &str) -> ! {
    eprintln!("oximg: {msg} (try --help)");
    std::process::exit(2);
}

const RESIZE_USAGE: &str = "usage: oximg resize <in> <max_w> <max_h> <out> [-q N] [-f fmt] \
     [--preset P] [--icc keep|strip] [--[no-]auto-rotate] [--crop[=ANCHOR]|--outside]";

/// `--icc keep|strip`, shared by resize and strip: `Some(true)` keeps.
fn icc_flag(it: &mut std::slice::Iter<'_, String>) -> Option<bool> {
    let v = it
        .next()
        .unwrap_or_else(|| usage_error("--icc needs a value"));
    Some(match v.as_str() {
        "keep" => true,
        "strip" => false,
        _ => usage_error(&format!("unknown --icc {v:?} (keep|strip)")),
    })
}

/// `oximg resize <in> <max_w> <max_h> <out> [options]`
pub fn resize(args: &[String]) -> anyhow::Result<()> {
    // Same fail-closed startup contract as the server: a set-but-invalid
    // OXIMG_* knob is a fatal configuration error, never a silent default.
    if let Err(e) = oximg::config_validate() {
        eprintln!("oximg: fatal: {e}");
        std::process::exit(2);
    }
    let mut positional: Vec<&str> = Vec::new();
    let mut quality = 80.0f32;
    let mut explicit: Option<ImageFormat> = None;
    let mut encoder = Encoder::Jpegli;
    // Per-call overrides of OXIMG_ICC / OXIMG_AUTO_ROTATE (the library
    // resolves flag > env > default), so one image can be treated
    // differently without touching the process environment.
    let mut icc = None;
    let mut auto_rotate = None;
    let mut resize_mode = ResizeMode::Inside;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-q" | "--quality" => {
                let v = it
                    .next()
                    .unwrap_or_else(|| usage_error("--quality needs a value"));
                quality = v
                    .parse()
                    .ok()
                    .filter(|q| (1.0..=100.0).contains(q))
                    .unwrap_or_else(|| usage_error(&format!("invalid quality {v:?} (1-100)")));
            }
            "-f" | "--format" => {
                let v = it
                    .next()
                    .unwrap_or_else(|| usage_error("--format needs a value"));
                explicit = Some(ImageFormat::from_token(v).unwrap_or_else(|| {
                    usage_error(&format!(
                        "unknown format {v:?} ({})",
                        ImageFormat::output_token_hint()
                    ))
                }));
            }
            "--preset" => {
                let v = it
                    .next()
                    .unwrap_or_else(|| usage_error("--preset needs a value"));
                // Unlike the server's PRESET env (which falls back to the
                // default), an explicitly typed flag value must not be
                // silently reinterpreted.
                encoder = match v.as_str() {
                    "jpegli" => Encoder::Jpegli,
                    "fast" => Encoder::MozFast,
                    "small" => Encoder::MozSmall,
                    _ => usage_error(&format!("unknown preset {v:?} (jpegli|fast|small)")),
                };
            }
            "--icc" => icc = icc_flag(&mut it),
            "--auto-rotate" => auto_rotate = Some(true),
            "--no-auto-rotate" => auto_rotate = Some(false),
            flag if flag == "--crop" || flag == "--outside" || flag.starts_with("--crop=") => {
                let mode = match flag.strip_prefix("--crop=") {
                    // The anchor names are the route's: `--crop=top-left`
                    // is `/resize/crop:top-left/`, from the same table.
                    Some(anchor) => crate::MODE_WORDS
                        .iter()
                        .find(|(word, _)| word.strip_prefix("crop:") == Some(anchor))
                        .map(|&(_, mode)| mode)
                        .unwrap_or_else(|| {
                            usage_error(&format!(
                                "unknown --crop anchor {anchor:?} (top|bottom|left|right|\
                                 top-left|top-right|bottom-left|bottom-right)"
                            ))
                        }),
                    None if flag == "--crop" => ResizeMode::Crop(CropAnchor::CENTER),
                    None => ResizeMode::Outside,
                };
                if resize_mode != ResizeMode::Inside && resize_mode != mode {
                    usage_error("--crop, --crop=ANCHOR and --outside cannot be combined");
                }
                resize_mode = mode;
            }
            flag if flag.starts_with('-') && flag.len() > 1 => {
                usage_error(&format!("unknown option {flag:?}"))
            }
            p => positional.push(p),
        }
    }
    let [input, max_w, max_h, output] = positional[..] else {
        usage_error(RESIZE_USAGE);
    };
    // 0 = unconstrained axis, spelled u32::MAX in Params (the library's
    // "no downscale bound"). Unlike the server, 0 0 is allowed here:
    // "re-encode at the source's own size" is a useful one-shot
    // transcode, and the CLI has no reason to refuse it.
    let dim = |v: &str, name: &str| -> u32 {
        match v.parse() {
            Ok(0) => u32::MAX,
            Ok(d) => d,
            Err(_) => usage_error(&format!("invalid {name} {v:?}")),
        }
    };
    let (max_width, max_height) = (dim(max_w, "max_w"), dim(max_h, "max_h"));
    // A mode is a shape, and a free axis leaves no shape to cover. The
    // library treats it as a plain fit; a request that asks for a mode
    // and gets a fit is more likely a missing argument, so refuse it.
    if resize_mode != ResizeMode::Inside && (max_width == u32::MAX || max_height == u32::MAX) {
        usage_error("--crop and --outside need both max_w and max_h");
    }
    let params = Params {
        max_width,
        max_height,
        quality,
        encoder,
        // Precedence mirrors the server URL grammar: explicit flag >
        // output extension > source format.
        output: explicit.or_else(|| format_from_ext(output)),
        icc,
        auto_rotate,
        resize_mode,
        ..Default::default()
    };
    let (bytes, format) = pipeline::process_path(std::path::Path::new(input), &params)
        .with_context(|| format!("process {input}"))?;
    // Same reporting threshold as the server: useful for sizing a cap
    // against a corpus offline, one file at a time.
    if let Some(report) = pipeline::decode_report_above_threshold() {
        eprintln!("oximg: decoded-bytes file={input:?} {report}");
    }
    std::fs::write(output, &bytes).with_context(|| format!("write {output}"))?;
    // Summary on stderr: stdout stays clean for scripting.
    let (_, w, h) = pipeline::probe(&bytes)?;
    eprintln!(
        "oximg: wrote {output} ({} bytes, {w}x{h}, {})",
        bytes.len(),
        format.content_type()
    );
    Ok(())
}

/// `oximg strip <in> <out> [--icc keep|strip] [--auto-rotate] [--json]`
pub fn strip(args: &[String]) -> anyhow::Result<()> {
    // OXIMG_ICC is the --icc default, so it is validated like resize's
    // knobs: a typo must not silently keep (or drop) a profile.
    if let Err(e) = oximg::config_validate() {
        eprintln!("oximg: fatal: {e}");
        std::process::exit(2);
    }
    const USAGE: &str = "usage: oximg strip <in> <out> [--icc keep|strip] [--auto-rotate] [--json]";
    let mut positional: Vec<&str> = Vec::new();
    let mut params = pipeline::StripParams::default();
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "--icc" => params.icc = icc_flag(&mut it),
            "--auto-rotate" => params.auto_rotate = true,
            "--json" => json = true,
            flag if flag.starts_with('-') && flag.len() > 1 => {
                usage_error(&format!("unknown option {flag:?}"))
            }
            p => positional.push(p),
        }
    }
    let [input, output] = positional[..] else {
        usage_error(USAGE);
    };
    let bytes = std::fs::read(input).with_context(|| format!("read {input}"))?;
    let stripped = pipeline::strip(&bytes, &params).with_context(|| format!("strip {input}"))?;
    std::fs::write(output, &stripped.bytes).with_context(|| format!("write {output}"))?;
    // Summary on stderr, like resize: what went, and what was kept back.
    let removed = if stripped.removed.is_empty() {
        "nothing to remove".to_string()
    } else {
        let names: Vec<String> = stripped
            .removed
            .iter()
            .map(|r| match r.count {
                1 => r.name.clone(),
                n => format!("{} x{n}", r.name),
            })
            .collect();
        format!(
            "removed {} bytes: {}",
            stripped.removed.iter().map(|r| r.bytes).sum::<usize>(),
            names.join(", ")
        )
    };
    let kept = match (
        stripped.orientation,
        stripped.rotated,
        &stripped.not_rotated,
    ) {
        (Some(o), _, Some(why)) => format!("; kept orientation {o}, not rotated: {why}"),
        (Some(o), _, None) => format!("; kept orientation {o}"),
        (None, Some(o), _) => format!("; rotated orientation {o} upright"),
        (None, None, _) => String::new(),
    };
    eprintln!(
        "oximg: wrote {output} ({} bytes, {}; {removed}{kept})",
        stripped.bytes.len(),
        stripped.format.content_type(),
    );
    if json {
        println!("{}", strip_json(&stripped));
    }
    Ok(())
}

/// The `--json` report (#176): the library's [`pipeline::Stripped`]
/// minus the bytes, for callers that branch on the outcome (the Ruby
/// gem's `Oximg::Stripped`). Only printed once the output is written;
/// a failure is a non-zero exit with the reason on stderr, as without
/// `--json`. `not_rotated.code` is the contract, `message` is not.
fn strip_json(s: &pipeline::Stripped) -> serde_json::Value {
    serde_json::json!({
        "bytes": s.bytes.len(),
        "content_type": s.format.content_type(),
        "removed": s
            .removed
            .iter()
            .map(|r| serde_json::json!({ "name": r.name, "count": r.count, "bytes": r.bytes }))
            .collect::<Vec<_>>(),
        "orientation": s.orientation,
        "rotated": s.rotated,
        "not_rotated": s.not_rotated.as_ref().map(|n| serde_json::json!({
            "code": n.code.as_str(),
            "message": n.message,
        })),
    })
}

/// `oximg probe <file> [--json]` — the probe example as a shipped command.
pub fn probe(args: &[String]) -> anyhow::Result<()> {
    const USAGE: &str = "usage: oximg probe <file> [--json]";
    let mut positional: Vec<&str> = Vec::new();
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "--json" => json = true,
            flag if flag.starts_with('-') && flag.len() > 1 => {
                usage_error(&format!("unknown option {flag:?}"))
            }
            p => positional.push(p),
        }
    }
    let [input] = positional[..] else {
        usage_error(USAGE);
    };
    let bytes = std::fs::read(input).with_context(|| format!("read {input}"))?;
    let header = pipeline::probe_header(&bytes)?;
    let (format, w, h) = (header.format, header.width, header.height);
    let source = pipeline::probe_source(&bytes)?;
    if json {
        println!("{}", probe_json(&header, &source));
        return Ok(());
    }
    // A non-upright source names its orientation and the frame a viewer
    // shows. First after the comma, ahead of the animation summary, so
    // the gem reads it at a fixed place; omitted at 1, so an upright
    // source prints the line it always has.
    let orientation = match header.orientation {
        1 => String::new(),
        o => format!(
            ", orientation {o} (displayed {}x{})",
            header.display_width(),
            header.display_height()
        ),
    };
    // Frame count and duration are what the animation budgets
    // (OXIMG_MAX_ANIM_FRAMES / OXIMG_MAX_ANIM_WORK) are spent against,
    // so an operator can price a source here before serving it.
    let anim = match source.animation {
        Some(a) => format!(
            ", {} frames, {}ms, {}",
            a.frames,
            a.duration_ms,
            match a.loop_count {
                0 => "looping forever".to_string(),
                1 => "playing once".to_string(),
                n => format!("playing {n} times"),
            }
        ),
        None => String::new(),
    };
    // Last, so every earlier field stays where a reader of the line
    // finds it, and on a still too: a GIF cut inside its first frame
    // has no summary to hang it on (#191).
    let incomplete = if source.complete == Some(false) {
        ", incomplete"
    } else {
        ""
    };
    println!(
        "{input}: {} {w}x{h} ({} stored pixels){orientation}{anim}{incomplete}",
        format.content_type(),
        w as u64 * h as u64
    );
    Ok(())
}

/// The `--json` report (#187): what the line says, plus the figure the
/// line leaves out. `animation` is null for a source that is not
/// animated; its `decode_work` is what `OXIMG_MAX_ANIM_DECODE_WORK` is
/// compared against, null where that budget prices nothing (an
/// animated WebP). `complete` is false for a GIF or WebP cut short,
/// animated or not, and null for a format the walk does not check
/// (#191). The Ruby gem's `Oximg.probe(animation: true)` reads this
/// when it has no probe library.
fn probe_json(header: &pipeline::Header, source: &pipeline::SourceProbe) -> serde_json::Value {
    serde_json::json!({
        "content_type": header.format.content_type(),
        "width": header.width,
        "height": header.height,
        "stored_pixels": header.width as u64 * header.height as u64,
        "orientation": header.orientation,
        "display_width": header.display_width(),
        "display_height": header.display_height(),
        "animation": source.animation.map(|a| serde_json::json!({
            "frames": a.frames,
            "duration_ms": a.duration_ms,
            "loop_count": a.loop_count,
            "decode_work": a.decode_work,
        })),
        "complete": source.complete,
    })
}

/// Map an output filename's extension to a format the same way the
/// server maps `@{fmt}` tokens; unknown extensions keep the source
/// format (the summary line makes the actual format visible).
///
/// `.gif` is the one extension refused outright rather than ignored.
/// Nothing here encodes GIF, so honoring it is impossible and ignoring it
/// would write some other codec's bytes under a `.gif` name — the same
/// mislabeled output the server rejects `@gif` for (`src/main.rs`), and
/// worse here, because the file is on disk by the time the summary line
/// could mention it. An explicit `-f` still wins, extension unread, as the
/// documented precedence says: `-f webp out.gif` is a name the caller
/// chose on purpose, not a format request oximg cannot meet.
fn format_from_ext(path: &str) -> Option<ImageFormat> {
    let ext = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    if ext == "gif" {
        usage_error("gif output is not supported (gif sources are decoded to webp)");
    }
    ImageFormat::from_token(&ext)
}
