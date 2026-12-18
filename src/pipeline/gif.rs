//! GIF decode. Input-only: nothing here encodes GIF, so a GIF request
//! comes back as whatever `@{fmt}` asked for, defaulting to WebP
//! (`super::default_target`). GIF-to-GIF was measured and rejected —
//! best case 80.7% of the source bytes against 25.2% for animated WebP
//! at the same visual score (docs/gif-evaluation.md §3).
//!
//! A GIF is a sequence of sub-rectangles painted onto one logical
//! screen, so even a *still* result needs the compositor: the first
//! frame may be smaller than the screen, and its palette may mark one
//! index transparent. This module renders that screen and hands the
//! pixels to the shared resize/encode path.
//!
//! Two paths share that compositor:
//!
//! * **animated** — every frame composited, resized, and streamed into
//!   libwebp's animation encoder, so an animated GIF comes back as
//!   animated WebP. Only for a WebP target, and only inside the
//!   `OXIMG_MAX_ANIM_*` budgets, because one such request can cost as
//!   much CPU as hundreds of still ones (docs/gif-evaluation.md §5).
//! * **still** — the first frame alone: for every other target, for
//!   single-frame sources, and as the degradation whenever a budget says
//!   no. A budget never fails a request; it serves less.
//!
//! Two things a GIF never carries, and so are absent here: an ICC
//! profile (the palette has nowhere to put one) and an EXIF orientation
//! (hence `target_dims` directly, not `resize_pixels_oriented`).

use super::*;
// `super::gif` is *this* module, which shadows the crate of the same
// name in the extern prelude — the leading `::` reaches past it.
use ::gif::{ColorOutput, DecodeOptions, DisposalMethod, Frame, MemoryLimit, Repeat};

// These codes describe successful GIF processing, including policy decisions
// that skip the animation scan. Failed requests stay in the error metrics.
#[derive(Clone, Copy)]
enum GifOutcome {
    Animated,
    Disabled,
    TargetStill,
    SingleFrame,
    FrameStep,
    FrameLimit,
    DecodeWorkLimit,
    EncodeWorkLimit,
    MemoryLimit,
    DurationLimit,
    SingleOutput,
}

const GIF_OUTCOMES: [&str; 11] = [
    "animated",
    "disabled",
    "target_still",
    "single_frame",
    "frame_step",
    "frame_limit",
    "decode_work_limit",
    "encode_work_limit",
    "memory_limit",
    "duration_limit",
    "single_output",
];
static GIF_OUTPUT_COUNTS: [std::sync::atomic::AtomicU64; GIF_OUTCOMES.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; GIF_OUTCOMES.len()];

/// Lifetime successful GIF pipeline calls by output decision. Coalesced HTTP
/// followers do not run the pipeline and are not counted again. Codes are
/// stable; new codes may be added. Disabled/non-WebP requests skip the scan,
/// so their counters include still sources too.
pub fn gif_output_counts() -> impl Iterator<Item = (&'static str, u64)> {
    GIF_OUTCOMES
        .iter()
        .zip(&GIF_OUTPUT_COUNTS)
        .map(|(&code, n)| (code, n.load(std::sync::atomic::Ordering::Relaxed)))
}

pub(super) struct GifReport {
    outcome: GifOutcome,
    // None means not scanned, rather than zero-cost input.
    work: Option<(usize, u64, u64)>,
    submitted_frames: usize,
}

impl GifReport {
    pub(super) fn new() -> Self {
        Self {
            outcome: GifOutcome::TargetStill,
            work: None,
            submitted_frames: 1,
        }
    }

    fn record(&self) {
        GIF_OUTPUT_COUNTS[self.outcome as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if crate::config::config().timing {
            eprintln!("oximg: gif-animation {self}");
        }
    }
}

// A dedicated JSON line, not the human timing sentence. Only fixed codes and
// integers enter this formatter; it also works without the server/serde feature.
impl std::fmt::Display for GifReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{{\"outcome\":\"{}\",\"submitted_frames\":{}",
            GIF_OUTCOMES[self.outcome as usize], self.submitted_frames
        )?;
        if let Some((frames, decode, encode)) = self.work {
            write!(
                f,
                ",\"source_frames\":{frames},\"decode_work\":{decode},\"encode_work\":{encode}"
            )?;
        } else {
            write!(
                f,
                ",\"source_frames\":null,\"decode_work\":null,\"encode_work\":null"
            )?;
        }
        write!(f, "}}")
    }
}

/// Logical screen size, without decoding a single frame:
/// `skip_frame_decoding` means nothing pixel-sized is allocated no
/// matter what the header claims, so this stays safe on untrusted input
/// ahead of any budget check.
pub(super) fn probe_gif(bytes: &[u8]) -> Result<(usize, usize)> {
    let mut opts = DecodeOptions::new();
    opts.skip_frame_decoding(true);
    let dec = opts
        .read_info(std::io::Cursor::new(bytes))
        .context("parse GIF")?;
    Ok((dec.width() as usize, dec.height() as usize))
}

pub(super) fn process_gif<R: std::io::Read>(
    s: &mut Scratch,
    mut reader: R,
    target: ImageFormat,
    p: &Resolved,
) -> Result<Vec<u8>> {
    s.srcbuf.clear();
    reader
        .read_to_end(&mut s.srcbuf)
        .context("read GIF source")?;
    // The decoder borrows the compressed source for as long as it runs,
    // while `resize_pixels_to` and `encode_output` want all of `s`.
    // Moving the buffer out for the decode keeps both borrows trivial
    // and still recycles the allocation, which is the point of scratch.
    let src = std::mem::take(&mut s.srcbuf);
    let out = process_gif_src(s, &src, target, p);
    s.srcbuf = src;
    out
}

fn process_gif_src(
    s: &mut Scratch,
    src: &[u8],
    target: ImageFormat,
    p: &Resolved,
) -> Result<Vec<u8>> {
    let mut report = GifReport::new();
    // WebP is the only target here that can carry an animation at all;
    // for the others the still path below is not a degradation, it is
    // the only thing the format can say.
    if target == ImageFormat::Webp
        && let Some(out) = try_animated(s, src, p, &mut report, AnimEncoder::new)?
    {
        report.record();
        return Ok(out);
    }
    let timing = crate::config::config().timing;
    let t0 = crate::clock::Instant::now();
    let (src_w, src_h, channels) = first_frame_into_chunk8(s, src, target, p)?;
    let t_dec = t0.elapsed();

    let t1 = crate::clock::Instant::now();
    let (dst_w, dst_h) = target_dims(src_w, src_h, p);
    resize_pixels_to(s, channels, src_w, src_h, dst_w, dst_h, p)?;
    let t_resize = t1.elapsed();

    let t2 = crate::clock::Instant::now();
    let out = encode_output(s, dst_w, dst_h, channels, target, p, None)?;
    report.record();
    if timing {
        eprintln!(
            "timing gif decode({src_w}x{src_h}x{channels})={:.1}ms resize={:.1}ms encode={:.1}ms",
            t_dec.as_secs_f64() * 1e3,
            t_resize.as_secs_f64() * 1e3,
            t2.elapsed().as_secs_f64() * 1e3
        );
    }
    Ok(out)
}

/// libwebp's working set for a `w x h` GIF frame. GIF alpha is one
/// bit, which VP8L codes far more cheaply than the general alpha case
/// `encode_cost` prices: 9.5 B/px measured for a noise frame with noise
/// transparency at the default quality (3000², M2 Max), against 37 for
/// 8-bit noise alpha. So: the RGB encode at the requested quality, which
/// is what moves with it, plus the one-bit alpha plane's share.
///
/// Only at the screen's own size, though: a resize filters the one-bit
/// alpha into intermediate values, and that alpha costs what any 8-bit
/// alpha does — `encode_cost`'s general RGBA price.
pub(super) fn gif_webp_encode_bytes(
    (src_w, src_h): (usize, usize),
    (w, h): (usize, usize),
    p: &Resolved,
) -> u64 {
    if (src_w, src_h) != (w, h) {
        return encode_cost(ImageFormat::Webp, w, h, 4, p);
    }
    let alpha = (w as u64).saturating_mul(h as u64).saturating_mul(4);
    encode_cost(ImageFormat::Webp, w, h, 3, p).saturating_add(alpha)
}

/// What libwebp's animation encoder retains per encoded frame pixel
/// until it assembles the file: measured 4.5 B/px for 1024² noise
/// frames with one-bit transparency (M2 Max), from the slope across
/// frame counts.
const ANIM_RETAINED_PER_PX: u64 = 6;

/// `WebPAnimEncoder`'s own RGBA canvases (the previous frame, its
/// disposed copy, the current frame's copy) and candidate rectangles:
/// ~17 B per canvas pixel measured, from the same runs' intercept.
const ANIM_CANVASES_PER_PX: u64 = 20;

/// Composite the first frame onto the logical screen, leaving the
/// pixels in `chunk8`. Returns (width, height, channels) — 3 channels
/// when the result turned out opaque, which most GIFs are.
///
/// Animated sources render this first frame, like other image proxies
/// and like the animated-WebP path above.
fn first_frame_into_chunk8(
    s: &mut Scratch,
    src: &[u8],
    target: ImageFormat,
    p: &Resolved,
) -> Result<(usize, usize, usize)> {
    let mut dec = decoder(src)?;
    let (src_w, src_h) = (dec.width() as usize, dec.height() as usize);
    anyhow::ensure!(src_w > 0 && src_h > 0, "GIF logical screen is empty");
    check_src_pixels(src_w, src_h)?;
    let (out_w, out_h) = target_dims(src_w, src_h, p);
    let mut cost = DecodeCost::staged(src_w, src_h, 4);
    // Two frame-sized buffers, not one: the decoder stages its own RGBA
    // frame next to the canvas that frame composites onto. The canvas is
    // the screen; the staged frame is the frame's own rectangle, which a
    // writer may make larger than the screen — priced from the header so
    // that shape cannot slip past the cap (see `first_frame_px`).
    let canvas_bytes = cost.staged_bytes;
    cost.staged_bytes =
        canvas_bytes.saturating_add(first_frame_px(src).saturating_mul(4).max(canvas_bytes));
    let mut cost = cost
        .with_full_frame_resize((src_w, src_h), (out_w, out_h), 4, p)
        .with_encode(Some(target), out_w, out_h, 4, p)
        .with_compressed(src.len() + s.held_source_bytes);
    if target == ImageFormat::Webp {
        cost.encode_bytes = gif_webp_encode_bytes((src_w, src_h), (out_w, out_h), p);
    }
    check_decoded_bytes(cost, "GIF")?;

    // Transparent background, then paint: a first frame smaller than
    // the screen leaves the rest showing through, which is what a
    // browser renders before any later frame covers it. The fill is
    // required — scratch buffers keep the previous request's pixels.
    let canvas = scratch_u8(&mut s.chunk8, src_w * src_h * 4);
    canvas.fill(0);
    let frame = dec
        .read_next_frame()
        .context("decode GIF frame")?
        .context("GIF has no frames")?;
    draw_frame(canvas, src_w, src_h, frame);

    Ok((
        src_w,
        src_h,
        compact_if_opaque(&mut s.chunk8, src_w * src_h),
    ))
}

/// The first frame's rectangle, in pixels, read from headers alone.
///
/// The still path decodes exactly one frame, and the decoder expands that
/// frame's own rectangle — which a writer may make *larger* than the
/// logical screen, since [`draw_frame`] clips only afterwards and
/// `check_frame_consistency` is off. Pricing the staged buffer at the
/// screen area would therefore under-count exactly the shape an attacker
/// picks: a 1x1 screen carrying one 8000x8000 frame.
///
/// One extra `skip_frame_decoding` parse, which allocates nothing
/// pixel-sized. Zero on a header that cannot be read at all — the real
/// decode is a few lines later and is where that error gets reported.
fn first_frame_px(src: &[u8]) -> u64 {
    let mut opts = DecodeOptions::new();
    opts.skip_frame_decoding(true);
    opts.check_frame_consistency(false);
    let Ok(mut dec) = opts.read_info(std::io::Cursor::new(src)) else {
        return 0;
    };
    match dec.next_frame_info() {
        Ok(Some(f)) => u64::from(f.width) * u64::from(f.height),
        _ => 0,
    }
}

/// Header-only summary of a GIF's animation: everything needed to price
/// the animated path, and to answer `probe_animation`, without decoding
/// a pixel.
#[derive(Default)]
pub(super) struct GifScan {
    pub width: usize,
    pub height: usize,
    /// Frames whose *metadata* parsed. The LZW payloads are skipped
    /// here, so a frame counted may still fail to decode; the encode
    /// loop stops at that point and keeps what it has.
    pub frames: usize,
    /// Sum of the normalized frame delays — see [`delay_ms`], which is
    /// also what the encoder emits, so this is the output's duration and
    /// not merely the source's.
    pub duration_ms: u64,
    /// Whether any frame asks for [`DisposalMethod::Previous`], the one
    /// disposal that needs a second canvas.
    pub needs_previous: bool,
    /// The largest frame *rectangle* seen, in pixels. Not redundant with
    /// the screen: a writer may emit a frame bigger than the logical
    /// screen, and while [`draw_frame`] clips it, the decoder has
    /// already expanded the whole thing — so this, not the screen area,
    /// is what the staged frame buffer costs.
    pub max_frame_px: u64,
    /// CPU work proxy, not bytes or elapsed time: every source frame pays
    /// at least one canvas, and an oversized rectangle pays its full LZW
    /// expansion even though composition later clips it to the canvas.
    pub decode_work: u64,
    /// Total plays, in WebP's spelling: 0 = forever. Converted from
    /// GIF's own counting — see [`scan_gif`].
    pub loop_count: u32,
    /// Whether the walk ended at the trailer (`0x3B`) rather than at a
    /// parse error (#191), however many frames it saw. Reporting only:
    /// the budgets are priced by `frames` either way, so a truncated GIF
    /// costs what arrived.
    pub complete: bool,
}

/// Walk every frame header. Cheap by construction: `skip_frame_decoding`
/// discards the compressed payloads instead of expanding them, so this
/// costs one linear pass over the source and allocates nothing
/// pixel-sized — safe to run on untrusted input ahead of any budget.
///
/// A parse error part-way through ends the walk rather than failing:
/// what a truncated GIF has is however many complete frames arrived, and
/// that is exactly the number the budgets should be told about.
pub(super) fn scan_gif(src: &[u8]) -> Result<GifScan> {
    let mut opts = DecodeOptions::new();
    opts.skip_frame_decoding(true);
    // The same tolerance as `decoder`, and for a harder reason than
    // taste: if the scan stopped at the first out-of-bounds rectangle
    // while the decode below drew it, the budgets would be priced
    // against fewer frames than actually get encoded.
    opts.check_frame_consistency(false);
    let mut dec = opts
        .read_info(std::io::Cursor::new(src))
        .context("parse GIF")?;
    let mut scan = GifScan {
        width: dec.width() as usize,
        height: dec.height() as usize,
        ..Default::default()
    };
    // gif 0.14 answers `Ok(None)` only once it has read the trailer
    // block; a source that runs out first is `UnexpectedEof`, and
    // garbage mid-stream a format error. Both end the walk the same way,
    // so `complete` is "trailer seen", not "not truncated".
    loop {
        let f = match dec.next_frame_info() {
            Ok(Some(f)) => f,
            Ok(None) => {
                scan.complete = true;
                break;
            }
            Err(_) => break,
        };
        scan.frames += 1;
        scan.duration_ms += u64::from(delay_ms(f.delay));
        scan.needs_previous |= f.dispose == DisposalMethod::Previous;
        scan.max_frame_px = scan
            .max_frame_px
            .max(u64::from(f.width) * u64::from(f.height));
        let frame_px = u64::from(f.width) * u64::from(f.height);
        let canvas_px = (scan.width as u64) * (scan.height as u64);
        scan.decode_work = scan.decode_work.saturating_add(frame_px.max(canvas_px));
    }
    // Read after the walk, not before: the loop-count extension is an
    // application block that may sit anywhere, and by now the whole file
    // has been parsed.
    scan.loop_count = match dec.repeat() {
        Repeat::Infinite => 0,
        // A file with no loop extension reports Finite(0), which means
        // "show it once" — 1 in WebP, where 0 means forever.
        Repeat::Finite(0) => 1,
        // The two formats count differently: GIF's Netscape value is the
        // repeats *after* the first play, WebP's is the total number of
        // plays. So a finite count gains the initial play — the same
        // conversion libwebp's own gif2webp applies by default
        // (`loop_count += 1` for 0 < n < 65535; its
        // `-loop_compatibility` flag is what *skips* the adjustment, for
        // Chrome M62 and older). Clamped at WebP's 16-bit ceiling,
        // which libwebp likewise leaves alone.
        Repeat::Finite(n) => u32::from(n).saturating_add(1).min(65535),
    };
    Ok(scan)
}

/// GIF delays are centiseconds, and a great many files store 0 or 1,
/// which means "as fast as the player can" rather than a real duration.
/// oximg substitutes 10 cs: emitted literally, a 0 ms frame asks the
/// player for an unbounded frame rate, and WebP has no way to spell "as
/// fast as possible". This is the one place the output's timing is
/// deliberately not the source's.
fn delay_ms(delay_cs: u16) -> u32 {
    if delay_cs <= 1 {
        100
    } else {
        u32::from(delay_cs) * 10
    }
}

// A monomorphized sink lets the benchmark capture the exact encoder input
// in a separate run, without copies or retained reference frames in timed runs.
pub(super) trait AnimationSink {
    fn add(&mut self, rgba: &[u8], ts_ms: i32) -> Result<()>;
    fn finish(self, total_ms: i32) -> Result<Vec<u8>>;
}

impl AnimationSink for AnimEncoder {
    fn add(&mut self, rgba: &[u8], ts_ms: i32) -> Result<()> {
        self.add(rgba, ts_ms)
    }

    fn finish(self, total_ms: i32) -> Result<Vec<u8>> {
        self.finish(total_ms)
    }
}

/// Animated GIF to animated WebP, or `None` to leave the request on the
/// still path.
///
/// Every "no" here is a degradation, never an error — including the
/// global memory cap, which a still of the same source would pass. Input
/// errors are also a `None`, so that the still path stays the single
/// place a broken GIF is reported and there is one message per failure
/// mode rather than two.
///
/// *Staging* memory stays O(canvas) however many frames arrive: frames
/// are composited, resized and handed to the encoder one at a time, so no
/// buffer here grows with the frame count. The encoder is the other half
/// of the story — `WebPAnimEncoder` retains every frame it has compressed
/// until `Assemble`, so peak memory does grow with the animation. That
/// part is estimated below (`ANIM_RETAINED_PER_PX` per encoded pixel,
/// plus the encoder's canvases) and bounded by
/// `OXIMG_MAX_ANIM_WORK`, not by the canvas.
pub(super) fn try_animated<E: AnimationSink>(
    s: &mut Scratch,
    src: &[u8],
    p: &Resolved,
    report: &mut GifReport,
    encoder: impl FnOnce(usize, usize, u32, &Resolved) -> Result<E>,
) -> Result<Option<Vec<u8>>> {
    let cfg = crate::config::config();
    if !cfg.gif_animation {
        report.outcome = GifOutcome::Disabled;
        return Ok(None);
    }
    let Ok(scan) = scan_gif(src) else {
        return Ok(None);
    };
    let (cw, ch) = (scan.width, scan.height);
    let step = cfg.anim_frame_step.max(1);
    // An upper bound on frames encoded, not a prediction: identical
    // adjacent frames are merged during the loop below, which can only
    // lower it. Budgeting the bound keeps every allocation and every
    // decision ahead of the first decoded pixel.
    let encoded = scan.frames.div_ceil(step);
    // Crop resizes every frame to the covering size, then crops the
    // same anchored rectangle out of each, exactly as a still. The
    // encoder and its budgets see only the cropped frame.
    let (rw, rh) = target_dims(cw, ch, p);
    let (out_w, out_h, left, top) = match p.crop_box() {
        Some((bw, bh, anchor)) => crop_rect(rw, rh, bw, bh, anchor),
        None => (rw, rh, 0, 0),
    };
    let cropped = (out_w, out_h) != (rw, rh);
    let work = (encoded as u64).saturating_mul((out_w as u64).saturating_mul(out_h as u64));
    report.work = Some((scan.frames, scan.decode_work, work));
    // A single frame *is* the still path, and wrapping it in an
    // animation container would only add bytes.
    if encoded < 2 || cw == 0 || ch == 0 {
        report.outcome = if scan.frames < 2 || cw == 0 || ch == 0 {
            GifOutcome::SingleFrame
        } else {
            GifOutcome::FrameStep
        };
        return Ok(None);
    }
    // Independent budgets: neither smaller output nor frame stepping
    // avoids decoding and compositing the intervening source frames.
    if scan.frames > cfg.max_anim_frames {
        report.outcome = GifOutcome::FrameLimit;
        return Ok(None);
    }
    if cfg
        .max_anim_decode_work
        .is_some_and(|cap| scan.decode_work > cap)
    {
        report.outcome = GifOutcome::DecodeWorkLimit;
        return Ok(None);
    }
    if check_src_pixels(cw, ch).is_err() {
        return Ok(None);
    }
    // libwebp's frame timestamps are `i32` milliseconds. A duration that
    // does not fit cannot be spelled: the saturating adds below would
    // hand equal start times to the tail frames, silently collapsing
    // their durations, and the flush would report a duration the source
    // never had. Only reachable with OXIMG_MAX_ANIM_FRAMES raised far
    // past its default, since one frame is at most 655_350 ms — but a
    // knob is not a promise, so check rather than assume.
    if scan.duration_ms > i32::MAX as u64 {
        report.outcome = GifOutcome::DurationLimit;
        return Ok(None);
    }
    if work > cfg.max_anim_work {
        report.outcome = GifOutcome::EncodeWorkLimit;
        return Ok(None);
    }

    let mut cost = DecodeCost::staged(cw, ch, 4);
    // The canvas, the decoder's staged frame, and — only when a source
    // asks for it — the snapshot the Previous disposal restores from.
    // The canvas and the snapshot are the screen; the staged frame is
    // whatever the *largest frame rectangle* is, which a writer may make
    // bigger than the screen. Pricing that one at the screen area would
    // under-count precisely the shape an attacker would choose: a 1x1
    // screen carrying 8000x8000 frames reads as 28 bytes while the
    // decoder expands 256 MB.
    let canvas_bytes = cost.staged_bytes;
    cost.staged_bytes = canvas_bytes
        .saturating_add(scan.max_frame_px.saturating_mul(4).max(canvas_bytes))
        .saturating_add(if scan.needs_previous { canvas_bytes } else { 0 });
    let mut cost = cost
        .with_full_frame_resize((cw, ch), (rw, rh), 4, p)
        .with_compressed(src.len() + s.held_source_bytes);
    // Unscaled, the canvas is encoded in place, so a crop needs a frame
    // of its own. Scaled, the crop happens inside the resize output.
    if cropped && (cw, ch) == (rw, rh) {
        cost.output_bytes = cost.output_bytes.saturating_add(
            (out_w as u64)
                .saturating_mul(out_h as u64)
                .saturating_mul(4),
        );
    }
    // libwebp retains every frame it has compressed until Assemble:
    // 0.11 B per encoded pixel across the corpus in
    // docs/gif-evaluation.md §5, but 4.5 on noise frames (issue #130),
    // which a hostile upload can choose and the header cannot rule out.
    cost.output_bytes = cost
        .output_bytes
        .saturating_add(work.saturating_mul(ANIM_RETAINED_PER_PX));
    // And each frame passes through the same libwebp encoder a still
    // does, next to the animation encoder's own canvases.
    cost.encode_bytes = gif_webp_encode_bytes((cw, ch), (out_w, out_h), p).saturating_add(
        (out_w as u64)
            .saturating_mul(out_h as u64)
            .saturating_mul(ANIM_CANVASES_PER_PX),
    );
    // Over the global cap this animation would be a 413 — but the same
    // GIF as a still fits comfortably, so treat the cap like the
    // animation budgets and serve less instead of refusing. The still
    // path runs its own check, so nothing escapes the cap.
    if cfg.max_decoded_bytes.is_some_and(|cap| cost.bytes() > cap) {
        report.outcome = GifOutcome::MemoryLimit;
        return Ok(None);
    }
    check_decoded_bytes(cost, "animated GIF")?;

    let mut dec = decoder(src)?;
    let canvas_len = cw * ch * 4;
    // Transparent background, as in the still path: whatever no frame
    // covers shows through, and scratch holds the previous request's
    // pixels until told otherwise.
    scratch_u8(&mut s.chunk8, canvas_len).fill(0);
    let mut enc = encoder(out_w, out_h, scan.loop_count, p).context(ServerFault)?;
    #[cfg(test)]
    capture::start(out_w, out_h, scan.loop_count);
    let mut ts = 0i32;
    let (mut index, mut emitted) = (0usize, 0usize);
    // The first frame always emits; after that only frames that changed
    // something, so a source that repeats a frame pays for it once and
    // the previous frame's duration absorbs the delay.
    let mut dirty = true;
    let (mut t_frames, mut t_encode) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    loop {
        let t = crate::clock::Instant::now();
        // A frame whose payload fails to decode ends the animation. The
        // scan above counted it from metadata alone, so this is where
        // truncation and corruption actually surface, and "show what
        // arrived" is the same rule the still path applies.
        let Ok(Some(frame)) = dec.read_next_frame() else {
            break;
        };
        let (delay, dispose) = (frame.delay, frame.dispose);
        let rect = (frame.left, frame.top, frame.width, frame.height);
        if dispose == DisposalMethod::Previous {
            let (canvas, prev) = (&s.chunk8[..canvas_len], &mut s.anim_prev);
            scratch_u8(prev, canvas_len).copy_from_slice(canvas);
        }
        dirty |= draw_frame(scratch_u8(&mut s.chunk8, canvas_len), cw, ch, frame);
        t_frames += t.elapsed();

        if emitted == 0 || (dirty && index % step == 0) {
            let t = crate::clock::Instant::now();
            // The canvas persists across frames, and resize_pixels_to
            // consumes chunk8 (at exact size it becomes out8). Unscaled,
            // the canvas already is the straight-alpha frame: encode it
            // in place, which also skips a full-canvas copy per frame.
            let frame_px = if (cw, ch) != (rw, rh) {
                resize_pixels_to(s, 4, cw, ch, rw, rh, p)?;
                if cropped {
                    crop_out8(s, rw, 4, (out_w, out_h), (left, top));
                }
                &s.out8[..out_w * out_h * 4]
            } else if cropped {
                crop_canvas(s, cw, (out_w, out_h), (left, top))
            } else {
                &s.chunk8[..canvas_len]
            };
            t_frames += t.elapsed();
            let t = crate::clock::Instant::now();
            #[cfg(test)]
            capture::frame(frame_px, ts);
            enc.add(frame_px, ts).context(ServerFault)?;
            t_encode += t.elapsed();
            emitted += 1;
            dirty = false;
        }
        // Timestamps are start times, so this advances *after* the add:
        // a frame that was skipped still moves the clock, which is how
        // the previous frame's duration absorbs it.
        ts = ts.saturating_add(delay_ms(delay) as i32);

        let t = crate::clock::Instant::now();
        // Disposal happens after the frame has been shown, and prepares
        // the canvas the next frame draws onto.
        match dispose {
            DisposalMethod::Background => {
                dirty |= clear_rect(scratch_u8(&mut s.chunk8, canvas_len), cw, ch, rect)
            }
            DisposalMethod::Previous => {
                let (canvas, prev) = (&mut s.chunk8, &s.anim_prev);
                dirty |= restore(&mut canvas[..canvas_len], &prev[..canvas_len]);
            }
            DisposalMethod::Any | DisposalMethod::Keep => {}
        }
        t_frames += t.elapsed();
        index += 1;
    }
    // Fewer than two frames actually made it — a truncated source, or one
    // whose frames all repeat the first. One frame *is* the still path, so
    // hand the request back: a plain WebP is smaller than a one-frame
    // animation container, and if nothing decoded at all the still path's
    // error message for this source is the canonical one.
    if emitted < 2 {
        report.outcome = GifOutcome::SingleOutput;
        return Ok(None);
    }
    let t = crate::clock::Instant::now();
    #[cfg(test)]
    capture::finish(ts);
    let out = enc.finish(ts).context(ServerFault)?;
    report.outcome = GifOutcome::Animated;
    report.submitted_frames = emitted;
    t_encode += t.elapsed();
    if cfg.timing {
        eprintln!(
            "timing gif-anim {cw}x{ch}->{out_w}x{out_h} frames={emitted}/{} \
             decode+composite+resize={:.1}ms encode={:.1}ms bytes={}",
            scan.frames,
            t_frames.as_secs_f64() * 1e3,
            t_encode.as_secs_f64() * 1e3,
            out.len()
        );
    }
    Ok(Some(out))
}

/// Crop on an unscaled animation: the canvas persists across frames,
/// so the crop goes to `out8` instead of happening in place. Kept out
/// of line so the fit path through `try_animated` compiles as before.
#[cold]
#[inline(never)]
fn crop_canvas(
    s: &mut Scratch,
    cw: usize,
    (out_w, out_h): (usize, usize),
    (left, top): (usize, usize),
) -> &[u8] {
    let row = out_w * 4;
    let out = scratch_u8(&mut s.out8, row * out_h);
    for (y, dst) in out.chunks_exact_mut(row).enumerate() {
        let from = ((top + y) * cw + left) * 4;
        dst.copy_from_slice(&s.chunk8[from..from + row]);
    }
    &s.out8[..row * out_h]
}

/// GIF's "restore to background" disposal, which in practice means
/// "clear to transparent": the frame's own rectangle is wiped before the
/// next frame draws. Returns whether anything changed.
fn clear_rect(
    canvas: &mut [u8],
    canvas_w: usize,
    canvas_h: usize,
    rect: (u16, u16, u16, u16),
) -> bool {
    let (fx, fy, fw, fh) = (
        rect.0 as usize,
        rect.1 as usize,
        rect.2 as usize,
        rect.3 as usize,
    );
    if fw == 0 || fx >= canvas_w || fy >= canvas_h {
        return false;
    }
    let cols = fw.min(canvas_w - fx);
    let mut changed = false;
    for row in 0..fh.min(canvas_h - fy) {
        let at = ((fy + row) * canvas_w + fx) * 4;
        let line = &mut canvas[at..at + cols * 4];
        changed |= line.iter().any(|&b| b != 0);
        line.fill(0);
    }
    changed
}

/// GIF's "restore to previous" disposal. Compared before copying so that
/// a restore which changes nothing does not force a duplicate frame into
/// the output.
fn restore(canvas: &mut [u8], prev: &[u8]) -> bool {
    if canvas == prev {
        return false;
    }
    canvas.copy_from_slice(prev);
    true
}

/// The one place decoder policy is set, so the still path and anything
/// that reads frames later cannot drift apart.
fn decoder(src: &[u8]) -> Result<::gif::Decoder<std::io::Cursor<&[u8]>>> {
    let mut opts = DecodeOptions::new();
    opts.set_color_output(ColorOutput::RGBA);
    // Frames whose rectangle escapes the logical screen are clipped by
    // `draw_frame`, not rejected: writers do emit them, and browsers
    // draw the part that lands. The memory limit below — not this
    // check — is what bounds an oversized frame.
    opts.check_frame_consistency(false);
    // A frame the configured pixel cap would refuse is not worth
    // decoding, so refuse it inside the decoder too. Its limit is
    // per-frame output bytes, which at RGBA is exactly 4 per pixel;
    // `max(1)` only because the type is NonZero.
    let cap = crate::config::config()
        .max_src_pixels
        .saturating_mul(4)
        .max(1);
    opts.set_memory_limit(MemoryLimit::Bytes(
        std::num::NonZeroU64::new(cap).expect("max(1) above"),
    ));
    opts.read_info(std::io::Cursor::new(src))
        .context("parse GIF")
}

/// GIF frame composition: opaque pixels overwrite the canvas,
/// transparent ones leave it alone. Binary alpha, no blending — a GIF
/// palette entry is either the transparent index or fully opaque.
///
/// Frame rectangles are clipped to the screen on both axes, so a
/// malformed frame that hangs off the edge draws the part that lands
/// instead of erroring. `chunks_exact` handles the other direction: a
/// truncated frame buffer yields fewer rows rather than panicking.
///
/// Returns whether any canvas pixel actually changed, which is how the
/// animated path recognizes a frame it does not need to encode.
fn draw_frame(canvas: &mut [u8], canvas_w: usize, canvas_h: usize, f: &Frame<'_>) -> bool {
    let (fw, fh) = (f.width as usize, f.height as usize);
    let (fx, fy) = (f.left as usize, f.top as usize);
    if fw == 0 || fx >= canvas_w || fy >= canvas_h {
        return false;
    }
    let cols = fw.min(canvas_w - fx);
    let rows = fh.min(canvas_h - fy);
    let mut changed = false;
    for (row, line) in f.buffer.chunks_exact(fw * 4).take(rows).enumerate() {
        let dst = ((fy + row) * canvas_w + fx) * 4;
        for (i, px) in line[..cols * 4].as_chunks::<4>().0.iter().enumerate() {
            if px[3] == 0 {
                continue;
            }
            let at = dst + i * 4;
            changed |= canvas[at..at + 4] != *px;
            canvas[at..at + 4].copy_from_slice(px);
        }
    }
    changed
}

/// Drop the alpha channel when no pixel uses it, and report the channel
/// count now in `chunk8`. Worth the scan: most GIFs are fully opaque,
/// and carrying a constant-255 channel costs a third more work in both
/// the resize and the encoder, plus an alpha plane in the output.
///
/// Compaction is a forward pass — pixel i writes 3i..3i+3 after reading
/// 4i..4i+3 — so it never clobbers unread input, the same trick as
/// `flatten_alpha_in_out8`.
fn compact_if_opaque(chunk8: &mut [u8], pixels: usize) -> usize {
    if chunk8[..pixels * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] != 255)
    {
        return 4;
    }
    for i in 0..pixels {
        chunk8.copy_within(i * 4..i * 4 + 3, i * 3);
    }
    3
}

#[cfg(test)]
mod work_tests {
    use super::*;

    #[test]
    fn scan_prices_each_rectangle_and_at_least_one_canvas_per_frame() {
        let mut bytes = Vec::new();
        {
            let mut enc = ::gif::Encoder::new(&mut bytes, 4, 3, &[0, 0, 0, 255, 0, 0]).unwrap();
            for (w, h) in [(6, 5), (2, 1), (3, 7)] {
                let f = Frame::from_indexed_pixels(w, h, vec![1; w as usize * h as usize], None);
                enc.write_frame(&f).unwrap();
            }
        }
        let scan = scan_gif(&bytes).unwrap();
        assert_eq!(scan.frames, 3);
        assert_eq!(scan.max_frame_px, 30);
        assert_eq!(scan.decode_work, 30 + 12 + 21);
    }
}

/// The exact frames handed to the animation encoder, so a test can
/// compare encoder input. The output itself is lossy WebP and cannot
/// prove pixels.
#[cfg(test)]
pub(super) mod capture {
    use std::cell::RefCell;

    #[derive(Debug, Default)]
    pub(crate) struct Capture {
        pub size: (usize, usize),
        pub loop_count: u32,
        pub frames: Vec<(i32, Vec<u8>)>,
        pub end: Option<i32>,
    }

    thread_local! {
        static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
    }

    /// Run `f` and return what it handed the encoder, if anything.
    pub(crate) fn record(f: impl FnOnce()) -> Option<Capture> {
        CAPTURE.with(|c| *c.borrow_mut() = None);
        f();
        CAPTURE.with(|c| c.borrow_mut().take())
    }

    pub(super) fn start(w: usize, h: usize, loop_count: u32) {
        CAPTURE.with(|c| {
            *c.borrow_mut() = Some(Capture {
                size: (w, h),
                loop_count,
                ..Capture::default()
            })
        });
    }

    pub(super) fn frame(px: &[u8], ts: i32) {
        CAPTURE.with(|c| {
            if let Some(c) = c.borrow_mut().as_mut() {
                c.frames.push((ts, px.to_vec()));
            }
        });
    }

    pub(super) fn finish(ts: i32) {
        CAPTURE.with(|c| {
            if let Some(c) = c.borrow_mut().as_mut() {
                c.end = Some(ts);
            }
        });
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;

    /// A noisy animation, so every resized frame differs, with uneven
    /// delays and a finite loop count to carry through.
    fn noisy_gif(w: u16, h: u16) -> Vec<u8> {
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        let palette: Vec<u8> = (0..256 * 3).map(|_| next()).collect();
        let mut bytes = Vec::new();
        {
            let mut enc = ::gif::Encoder::new(&mut bytes, w, h, &palette).unwrap();
            enc.set_repeat(Repeat::Finite(3)).unwrap();
            for (i, delay) in [4u16, 7, 2, 10].into_iter().enumerate() {
                let px: Vec<u8> = (0..usize::from(w) * usize::from(h))
                    .map(|_| next())
                    .collect();
                // A little transparency on one frame.
                let transparent = (i == 2).then_some(0);
                let mut f = Frame::from_indexed_pixels(w, h, px, transparent);
                f.delay = delay;
                enc.write_frame(&f).unwrap();
            }
        }
        bytes
    }

    fn encoder_input(src: &[u8], w: u32, h: u32, resize_mode: ResizeMode) -> capture::Capture {
        capture::record(|| {
            process(
                src,
                &Params {
                    max_width: w,
                    max_height: h,
                    output: Some(ImageFormat::Webp),
                    resize_mode,
                    ..Params::default()
                },
            )
            .unwrap();
        })
        .expect("the animation reached the encoder")
    }

    /// Animated crop equals "fit on one axis, then crop" for every
    /// frame the encoder sees, with the same timing and loop count.
    #[test]
    fn animated_crop_equals_single_axis_fit_then_crop() {
        let (gw, gh) = (61usize, 40usize);
        let src = noisy_gif(gw as u16, gh as u16);
        // Downscaled, smaller than the box on one axis (unscaled crop),
        // and an odd margin.
        for (bw, bh) in [(20, 20), (30, 9), (9, 30), (100, 30), (25, 17)] {
            let axis = if bw as u64 * gh as u64 >= bh as u64 * gw as u64 {
                (bw, u32::MAX)
            } else {
                (u32::MAX, bh)
            };
            let fit = encoder_input(&src, axis.0, axis.1, ResizeMode::Inside);
            let (iw, ih) = fit.size;
            for anchor in crate::pipeline::tests::ANCHORS {
                let got = encoder_input(&src, bw, bh, ResizeMode::Crop(anchor));
                let (cw, ch, left, top) =
                    crate::pipeline::tests::reference_crop(iw, ih, bw, bh, anchor);
                let at = format!("{bw}x{bh} {anchor:?}");
                assert_eq!(got.size, (cw, ch), "{at}: size");
                assert_eq!(got.loop_count, fit.loop_count, "{at}: loop");
                assert_eq!(got.end, fit.end, "{at}: total time");
                assert!(got.end.is_some());
                assert_eq!(got.frames.len(), fit.frames.len(), "{at}: frames");
                for ((gts, gpx), (fts, fpx)) in got.frames.iter().zip(&fit.frames) {
                    assert_eq!(gts, fts, "{at}: timestamp");
                    let mut want = Vec::with_capacity(cw * ch * 4);
                    for y in top..top + ch {
                        let row = (y * iw + left) * 4;
                        want.extend_from_slice(&fpx[row..row + cw * 4]);
                    }
                    assert!(*gpx == want, "{at} at {gts} ms: pixels differ");
                }
            }
        }
    }
}
