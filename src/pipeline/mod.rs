use anyhow::{Context, Result};
use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use jpeg_dec::{ColorSpace, Decompress};
use mozjpeg::Compress;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// sRGB u8 -> linear u16 (exact transfer function)
fn fwd_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let lin = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *v = (lin * 65535.0 + 0.5) as u16;
        }
        t
    })
}

/// The fwd LUT's values as f32 (exact: u16 -> f32 is lossless), for
/// kernels that stage u8 sources straight to f32.
fn fwd_lut_f32() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0f32; 256];
        let fwd = fwd_lut();
        for (d, &v) in t.iter_mut().zip(fwd.iter()) {
            *d = v as f32;
        }
        t
    })
}

/// linear u16 -> sRGB u8 (64KB global LUT, single lookup per component)
fn back_lut() -> &'static [u8; 65536] {
    static LUT: OnceLock<Box<[u8; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = vec![0u8; 65536].into_boxed_slice();
        for (i, v) in t.iter_mut().enumerate() {
            let lin = i as f64 / 65535.0;
            let s = if lin <= 0.003_130_8 {
                12.92 * lin
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            *v = (s * 255.0 + 0.5) as u8;
        }
        t.try_into().unwrap()
    })
}

/// How the source maps onto the `max_width` x `max_height` box. Every
/// mode keeps the content's aspect ratio and never enlarges; they
/// differ in what happens to the part of the source that does not
/// match the box's shape. Only [`ResizeMode::Inside`] works with one
/// axis left free (`u32::MAX`). The other modes need the box's shape,
/// so [`process`] and its variants refuse them with
/// [`ErrorKind::InvalidParams`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[non_exhaustive]
pub enum ResizeMode {
    /// Scale to fit inside the box. The default.
    #[default]
    Inside,
    /// Scale until the box is covered, then crop to the box's aspect
    /// ratio, keeping the part the anchor names
    /// ([`CropAnchor::CENTER`] for the middle). A source smaller than
    /// the box on some axis is only cropped to the box's shape.
    Crop(CropAnchor),
    /// Scale until the box is covered, and keep the whole frame: one
    /// side matches the box and the other is longer. This is the
    /// frame before the crop, for a page that crops on its own. A
    /// source smaller than the box comes back at its own size. The
    /// longer side stops at 8192 px.
    Outside,
}

/// Which part of the covering frame [`ResizeMode::Crop`] keeps, one
/// [`Align`] per axis, as CSS `object-position` keywords do. The
/// frame overflows the box on one axis only, so only that axis's
/// alignment moves the crop: on a wide frame a top-left anchor keeps
/// the same pixels as a left one.
///
/// Callers build one and read nothing back: the fields and their
/// getters stay private, so a later kind of anchor (a focal point, say)
/// can change what is inside without breaking callers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct CropAnchor {
    x: Align,
    y: Align,
}

impl CropAnchor {
    /// The middle of the frame: crop's default.
    pub const CENTER: Self = Self::new(Align::Center, Align::Center);

    /// `x` aligns the crop horizontally (`Start` is the left edge), `y`
    /// vertically (`Start` is the top edge).
    pub const fn new(x: Align, y: Align) -> Self {
        Self { x, y }
    }

    pub(crate) const fn x(self) -> Align {
        self.x
    }

    pub(crate) const fn y(self) -> Align {
        self.y
    }
}

/// Where a [`CropAnchor`] sits on one axis. `#[non_exhaustive]`: a
/// later release may add positions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[non_exhaustive]
pub enum Align {
    /// The left or top edge.
    Start,
    #[default]
    Center,
    /// The right or bottom edge.
    End,
}

impl Align {
    /// The offset of a span that leaves `free` pixels out. The centre
    /// rounds down, so an odd margin leaves the extra pixel on the
    /// right or bottom.
    fn offset(self, free: usize) -> usize {
        match self {
            Align::Start => 0,
            Align::Center => free / 2,
            Align::End => free,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Encoder {
    /// jpegli: trellis-class compression at roughly half the CPU of
    /// mozjpeg's trellis path. The default.
    #[default]
    Jpegli,
    /// mozjpeg fastest profile + optimized Huffman: libjpeg-turbo-class
    /// output at the lowest encode cost.
    MozFast,
    /// mozjpeg trellis + progressive: smallest mozjpeg output.
    MozSmall,
}

impl Encoder {
    /// Parse the PRESET env value; unknown values fall back to the default.
    pub fn from_preset(preset: &str) -> Self {
        match preset {
            "fast" => Encoder::MozFast,
            "small" => Encoder::MozSmall,
            _ => Encoder::Jpegli,
        }
    }
}

/// PNG encode effort, mirroring `OXIMG_PNG_EFFORT`'s levels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PngEffort {
    Fastest,
    Fast,
    Balanced,
    High,
}

/// Resize + re-encode parameters for [`process`] and friends.
///
/// Construct with `..Default::default()` and only set the fields you
/// care about — that keeps your build working if a future minor
/// version adds a field. (The struct keeps public fields rather than
/// `#[non_exhaustive]`, which would forbid struct-literal construction
/// across the crate boundary entirely, `..Default` included.)
///
/// The `Option` fields at the bottom are per-call overrides for knobs
/// that are otherwise process-global (`OXIMG_*` environment variables,
/// resolved once at first use): `None` keeps the env-configured
/// behavior byte-for-byte, `Some` takes precedence — so an embedder
/// can run different settings per call, in one process, without
/// touching the environment.
///
/// # Examples
///
/// Contradictory settings coexist in one process — the point of
/// per-call overrides:
///
/// ```
/// use oximg::pipeline::{ImageFormat, Params};
///
/// let thumbnail = Params {
///     max_width: 100,
///     max_height: 100,
///     output: Some(ImageFormat::Webp),
///     webp_quality: Some(40.0),
///     ..Params::default()
/// };
/// let content = Params {
///     max_width: 1600,
///     max_height: 1600,
///     webp_quality: Some(85.0),
///     ..Params::default()
/// };
/// assert_ne!(thumbnail.webp_quality, content.webp_quality);
/// ```
#[derive(Clone, Debug)]
pub struct Params {
    pub max_width: u32,
    pub max_height: u32,
    pub quality: f32,
    pub encoder: Encoder,
    /// Thread count for the resize stage (1 = single-threaded). Band threads
    /// are short bursts that deliberately bypass the CPU semaphore; they
    /// trade mild transient oversubscription for lower latency at light
    /// load.
    pub parallel: usize,
    /// Output format; None re-encodes in the sniffed source format
    /// (the original contract, byte-identical to before this field).
    pub output: Option<ImageFormat>,
    /// WebP encode quality (`OXIMG_WEBP_QUALITY`, default 75).
    pub webp_quality: Option<f32>,
    /// PNG encode effort (`OXIMG_PNG_EFFORT`). Unset, the default
    /// depends on the path: fast for lossless output, balanced when
    /// quantization is active (where effort buys ~2x the reduction).
    pub png_effort: Option<PngEffort>,
    /// Palette-quantize opaque PNG output (`OXIMG_PNG_QUANTIZE`,
    /// default off). Sources with an alpha channel always encode
    /// lossless RGBA regardless of this setting.
    pub png_quantize: Option<bool>,
    /// Quantized palette size, 2-256 (`OXIMG_PNG_QUANTIZE_COLORS`,
    /// default 256). Values outside the range are clamped.
    pub png_quantize_colors: Option<u16>,
    /// Apply EXIF/AVIF orientation (`OXIMG_AUTO_ROTATE`, default on).
    pub auto_rotate: Option<bool>,
    /// Carry the source ICC profile into the output (`OXIMG_ICC`,
    /// default on). `false` also selects the naive CMYK conversion,
    /// exactly like `OXIMG_ICC=0`.
    pub icc: Option<bool>,
    /// Background for alpha→JPEG flattening (`OXIMG_FLATTEN_BG`,
    /// default white).
    pub flatten_bg: Option<[u8; 3]>,
    /// Resize in linear light (`OXIMG_RESIZE`, default on; `false` =
    /// the srgb mode).
    pub linear_light: Option<bool>,
    /// AVIF encode quality (`OXIMG_AVIF_QUALITY`, default 55).
    #[cfg(feature = "avif")]
    pub avif_quality: Option<u8>,
    /// How the source maps onto the box (default [`ResizeMode::Inside`]).
    pub resize_mode: ResizeMode,
}

impl Default for Params {
    /// Re-encode at the source's own size and format, jpegli q80,
    /// single-threaded, every override unset (env-configured behavior).
    /// The dimension defaults are `u32::MAX`, i.e. no downscale bound —
    /// the pipeline never upscales, so this yields the original
    /// dimensions until a caller sets a smaller box.
    fn default() -> Self {
        Params {
            max_width: u32::MAX,
            max_height: u32::MAX,
            quality: 80.0,
            encoder: Encoder::Jpegli,
            parallel: 1,
            output: None,
            webp_quality: None,
            png_effort: None,
            png_quantize: None,
            png_quantize_colors: None,
            auto_rotate: None,
            icc: None,
            flatten_bg: None,
            linear_light: None,
            #[cfg(feature = "avif")]
            avif_quality: None,
            resize_mode: ResizeMode::Inside,
        }
    }
}

/// Refuse a mode with a free axis: there is no box shape to cover, and
/// a silent fit would hide a missing value. Every public entry point
/// that resizes calls this first, so a remote source is not fetched for
/// a request that must fail. It has to look at [`Params`]:
/// `clamp_to_format` later turns a free axis into the format's ceiling,
/// which looks bounded.
fn check_params(p: &Params) -> Result<(), Error> {
    if p.resize_mode != ResizeMode::Inside && (p.max_width == u32::MAX || p.max_height == u32::MAX)
    {
        return Err(Error::invalid_params(
            "crop and outside need both max_width and max_height",
        ));
    }
    Ok(())
}

/// The largest dimension the format's own container can express.
/// WebP's is a hard 14-bit field in the VP8 bitstream; the others
/// have no limit worth enforcing here (JPEG 65535 and PNG/AVIF 2^31
/// are past the decoded-pixel caps).
fn format_max_dimension(format: ImageFormat) -> Option<u32> {
    match format {
        ImageFormat::Webp => Some(16383),
        // GIF's logical screen fields are u16. Inert while GIF is
        // input-only (a source can never exceed it), and correct the
        // moment it isn't.
        ImageFormat::Gif => Some(65535),
        _ => None,
    }
}

/// Tighten a request's fit box to what the output format can hold.
/// Capping the box (rather than the fitted output) keeps `fit_dims`'
/// proportional scaling intact: a 2000x19708 source asked for
/// width=1920 as WebP comes out 1663x16383, the largest WebP that
/// still has the source's shape. Sources already inside the ceiling
/// are untouched — the box only ever shrinks, and never enlarges.
fn clamp_to_format(mut p: Resolved, target: ImageFormat) -> Resolved {
    let Some(cap) = format_max_dimension(target) else {
        return p;
    };
    // Crop promises the box's shape, so a box past the ceiling shrinks
    // as a whole. Capping each side alone would turn 20000x100 into
    // 16383x100 and change the crop's aspect ratio.
    if let Some((w, h, _)) = p.crop_box() {
        let long = w.max(h);
        if long > cap {
            let side = |v: u32| {
                ((u64::from(v) * u64::from(cap) + u64::from(long) / 2) / u64::from(long)).max(1)
                    as u32
            };
            p.max_width = side(w);
            p.max_height = side(h);
        }
        return p;
    }
    // Outside keeps the side that overflows the box, so that side needs
    // the ceiling too. The output then may not cover the box, as a fit
    // past the ceiling may not reach it.
    if p.cover_box().is_some() {
        p.outside_cap = p.outside_cap.min(cap);
    }
    // Not counted anywhere: the box is `u32::MAX` on an unconstrained
    // axis, so "the box was tightened" fires on almost every WebP
    // request while "the output was actually reduced" is only knowable
    // where the source dimensions are (four fit_dims call sites down).
    // The returned dimensions describe themselves; the README says so.
    p.max_width = p.max_width.min(cap);
    p.max_height = p.max_height.min(cap);
    p
}

/// The longest side [`ResizeMode::Outside`] lets overflow the box: the
/// per-axis limit of the HTTP route. With it, an outside request never
/// asks for a larger output than `/resize/8192/8192/...` already can,
/// so the mode adds no new maximum encode cost.
pub(crate) const OUTSIDE_MAX_SIDE: u32 = 8192;

/// The resize target for a source of `src_w` x `src_h` (displayed
/// orientation) under this request. Every path asks here rather than
/// calling [`fit_dims`] with the request's box, so a request shape
/// other than "fit within the box" changes one function.
fn target_dims(src_w: usize, src_h: usize, p: &Resolved) -> (usize, usize) {
    match p.cover_box() {
        // Crop and outside: fit on the one axis that needs the larger
        // scale, so the other axis covers the box. Crop then cuts in
        // `encode_output`. Outside keeps the frame whole, so its cap
        // bounds both sides: the one that overflows, and the box side
        // too when a library or CLI box is larger than the cap.
        Some((w, h)) => {
            let cap = match p.resize_mode {
                ResizeMode::Outside => p.outside_cap,
                _ => u32::MAX,
            };
            let width_wins = u64::from(w) * src_h as u64 >= u64::from(h) * src_w as u64;
            if width_wins {
                fit_dims(src_w, src_h, w.min(cap), cap)
            } else {
                fit_dims(src_w, src_h, cap, h.min(cap))
            }
        }
        None => fit_dims(src_w, src_h, p.max_width, p.max_height),
    }
}

/// The rectangle that crop cuts from a resized `w` x `h` frame for a
/// `box_w` x `box_h` box: the largest rectangle with the box's aspect
/// ratio that fits in both the frame and the box, placed by `anchor`.
/// Returns `(crop_w, crop_h, left, top)`.
fn crop_rect(
    w: usize,
    h: usize,
    box_w: u32,
    box_h: u32,
    anchor: CropAnchor,
) -> (usize, usize, usize, usize) {
    let (bw, bh) = (box_w as usize, box_h as usize);
    let (cw, ch) = if w >= bw && h >= bh {
        (bw, bh)
    } else if (w as u64) * (bh as u64) <= (h as u64) * (bw as u64) {
        // Relatively taller than the box: the width limits.
        (
            w,
            ((w as f64 * bh as f64 / bw as f64).round() as usize).clamp(1, h),
        )
    } else {
        (
            ((h as f64 * bw as f64 / bh as f64).round() as usize).clamp(1, w),
            h,
        )
    };
    (cw, ch, anchor.x().offset(w - cw), anchor.y().offset(h - ch))
}

/// Proportionally shrink to fit within max_w x max_h (never enlarges).
fn fit_dims(src_w: usize, src_h: usize, max_w: u32, max_h: u32) -> (usize, usize) {
    let scale = f64::min(
        max_w as f64 / src_w as f64,
        f64::min(max_h as f64 / src_h as f64, 1.0),
    );
    (
        ((src_w as f64 * scale).round() as usize).max(1),
        ((src_h as f64 * scale).round() as usize).max(1),
    )
}

/// The margin the *buffered* decode paths keep when the knob is unset.
///
/// Where a whole frame is staged at the decode size — CMYK/YCCK JPEG,
/// and WebP — shrink-on-load is not paying for quality, it is paying
/// for memory, and the exchange rate is nothing like the streaming
/// arm's. Measured on a 4000x2667 source into 750px: CMYK peaks at
/// 23.7 MB with this margin against 111.5 MB decoding full size, and
/// WebP at 21.7 MB against 133.9 MB. The quality those buy back (5.1
/// SSIMULACRA2 points for WebP) is not worth 6x the resident set in a
/// service whose whole point is fitting in a small container. The
/// streaming arm, where the decode size never materializes, pays no
/// such price and so defaults to no shrink at all.
pub(crate) const BUFFERED_DCT_MARGIN: f64 = 1.7;

/// Pick the smallest num (num/8 DCT scaling) whose decoded size stays at
/// or above target size x margin. libjpeg's scaled size is
/// ceil(dim * num / 8). `None` — the default — decodes at full size.
///
/// Against the linear-light reference the resize is built around,
/// shrink-on-load only ever costs quality, so it is off unless asked
/// for (an sRGB reference favors 1/4 and 1/2 instead; see issue #60).
/// The old default (1.7) was chosen believing that ~2x of headroom
/// let Lanczos recover what the DCT truncation dropped; a sweep of
/// every reachable numerator against a lossless ground truth
/// (bench/quality/dct_sweep.py, 100 DIV2K photographs, linear-light
/// reference) says otherwise. Full decode is the best cell at every
/// ratio from 2x to 14x, and only 6/8 stays within 0.5 SSIMULACRA2 of
/// it at every ratio it reaches. 1/2 costs 7.1 points at 2x and 2.7 at
/// 4x; 3/8, what 1.7 picks at 5.3x, costs 6.4. libjpeg's reduced IDCTs
/// average in gamma space, which is what the linear-light resize
/// exists to avoid.
fn dct_scale_num(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    margin: Option<f64>,
) -> u8 {
    let Some(margin) = margin else {
        return 8;
    };
    let (need_w, need_h) = (
        (dst_w as f64 * margin).ceil() as usize,
        (dst_h as f64 * margin).ceil() as usize,
    );
    for num in 1..=8u8 {
        let sw = (src_w * num as usize).div_ceil(8);
        let sh = (src_h * num as usize).div_ceil(8);
        if (sw >= need_w && sh >= need_h) || (sw >= src_w && sh >= src_h) {
            return num;
        }
    }
    8
}

/// Whether the default decode takes the linear-light 1/2 shrink
/// (`jpeg_dec::DecompressStarted::linear_shrink`): only when the half-size
/// decode still leaves at least 1.9x for the resampler in both
/// dimensions, a reduction of about 3.8x or more. (1.9 rather than 2
/// so that a 2040-wide photo fit into 512, 3.98x, qualifies.) Smaller
/// reductions decode at full size.
fn linear_shrink_applies(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> bool {
    src_w.div_ceil(2) * 10 >= 19 * dst_w && src_h.div_ceil(2) * 10 >= 19 * dst_h
}

fn dct_margin() -> Option<f64> {
    crate::config::config().dct_margin
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ImageFormat {
    Jpeg,
    Png,
    Webp,
    Avif,
    /// Decode-only. No GIF encoder ships here — a GIF source with no
    /// requested output becomes WebP (see [`default_target`]) — but the
    /// variant is a real format everywhere else: `sniff` returns it,
    /// `probe` reports it, and `content_type` names it.
    Gif,
}

impl ImageFormat {
    pub fn content_type(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Png => "image/png",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Avif => "image/avif",
            ImageFormat::Gif => "image/gif",
        }
    }

    /// Tokens [`from_token`](Self::from_token) accepts (`@{fmt}`,
    /// `format=`, `OXIMG_AUTO_FORMAT`, CLI `-f`).
    pub const OUTPUT_TOKENS: &[(&str, ImageFormat)] = &[
        ("jpg", ImageFormat::Jpeg),
        ("jpeg", ImageFormat::Jpeg),
        ("png", ImageFormat::Png),
        ("webp", ImageFormat::Webp),
        ("avif", ImageFormat::Avif),
    ];

    /// Tokens [`from_token`](Self::from_token) rejects but the URL
    /// grammar answers with 400 instead of treating as a filename.
    pub const REFUSED_OUTPUT_TOKENS: &[&str] = &["gif", "jxl"];

    /// Pipe-separated tokens for CLI / ctl usage errors, derived from
    /// [`OUTPUT_TOKENS`] so a new format cannot land in `from_token`
    /// while the hint still lists the old set.
    pub fn output_token_hint() -> String {
        Self::OUTPUT_TOKENS
            .iter()
            .map(|(tok, _)| *tok)
            .collect::<Vec<_>>()
            .join("|")
    }

    /// Parse an output-format token (the URL's `@{fmt}` suffix and the
    /// OXIMG_AUTO_FORMAT list). Unlike source extensions — which are
    /// never trusted — these name the *requested* output format.
    /// Returns Avif even in non-avif builds; availability is the
    /// caller's check (HTTP rejects before spending a CPU slot).
    ///
    /// Deliberately no `"gif"`: there is no GIF encoder here, so every
    /// caller that turns a token into an output format — `@{fmt}`,
    /// `format=`, OXIMG_AUTO_FORMAT, the CLI's output extension — is
    /// better served by rejecting it than by silently emitting
    /// something else under a `.gif` name.
    pub fn from_token(token: &str) -> Option<ImageFormat> {
        Self::OUTPUT_TOKENS
            .iter()
            .find(|(t, _)| *t == token)
            .map(|(_, f)| *f)
    }

    /// Detect the format from the first bytes; extensions are not trusted.
    fn sniff(header: &[u8; 12]) -> Option<ImageFormat> {
        if header.starts_with(&[0xFF, 0xD8]) {
            Some(ImageFormat::Jpeg)
        } else if header.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(ImageFormat::Png)
        } else if &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
            Some(ImageFormat::Webp)
        } else if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
            Some(ImageFormat::Gif)
        } else if &header[4..8] == b"ftyp"
            && (&header[8..12] == b"avif" || &header[8..12] == b"avis")
        {
            Some(ImageFormat::Avif)
        } else {
            None
        }
    }
}

/// What a source becomes when the request names no output format.
/// Normally the source's own format — the pipeline is a resizer first
/// and a transcoder second — except for the decode-only ones, which
/// have to land somewhere they can actually be encoded. GIF goes to
/// WebP: it is the only target that can carry both an animation and an
/// alpha channel, and at matched visual scores it measured ~3x smaller
/// than the best GIF-to-GIF variant on a real-world corpus — where
/// gifsicle `-O3` saved nothing at all on 9 of 15 files
/// (docs/gif-evaluation.md §3).
fn default_target(format: ImageFormat) -> ImageFormat {
    match format {
        ImageFormat::Gif => ImageFormat::Webp,
        other => other,
    }
}

/// Cheap header probe: format + *stored* source dimensions without
/// decoding pixels. EXIF orientation is not consulted — with
/// auto-rotation on (the default), `process` fits and emits the
/// *displayed* frame, so for orientations 5-8 its output axes are
/// swapped relative to these dimensions.
///
/// # Examples
///
/// ```
/// use oximg::pipeline::{self, ImageFormat};
///
/// let bytes = std::fs::read(concat!(
///     env!("CARGO_MANIFEST_DIR"),
///     "/tests/fixtures/photo.jpg"
/// ))?;
/// let (format, w, h) = pipeline::probe(&bytes)?;
/// assert_eq!(format, ImageFormat::Jpeg);
/// assert_eq!((w, h), (200, 150));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe(bytes: &[u8]) -> Result<(ImageFormat, usize, usize), Error> {
    probe_inner(bytes).map_err(|e| Error::classify(e, false))
}

/// First read [`probe_reader`] makes. Every fixture's header fits in
/// under 400 bytes, and 64 KiB also covers a camera's EXIF block.
const PROBE_FIRST_READ: usize = 64 << 10;

/// Like [`probe`], but reads only as much of `reader` as the header
/// needs, so a caller holding a file or a socket does not have to load
/// the whole source to learn its size.
///
/// How much that is cannot be known up front: a JPEG's frame header
/// sits behind every APP segment (one fixture carries 108 KB of ICC
/// profile before it), and a PNG's or GIF's behind every chunk or
/// extension before the image data. So the probe runs on the first
/// 64 KiB and, while it fails short of EOF, on twice as much. An error
/// is reported only once the whole source has been read, because a
/// short prefix fails with the same messages as a corrupt file (libjpeg
/// says `Bogus Huffman table definition` for both). The result is
/// therefore [`probe`]'s on the full bytes; on every prefix of every
/// fixture, a probe either failed or returned the full file's answer.
/// AVIF is the exception to bounded reads: a size-0 box can make a
/// prefix answer where the whole file fails, so an AVIF is read through
/// EOF before its answer counts.
///
/// # Examples
///
/// ```
/// use oximg::pipeline::{self, ImageFormat};
///
/// let file = std::fs::File::open(concat!(
///     env!("CARGO_MANIFEST_DIR"),
///     "/tests/fixtures/photo.jpg"
/// ))?;
/// let (format, w, h) = pipeline::probe_reader(file)?;
/// assert_eq!(format, ImageFormat::Jpeg);
/// assert_eq!((w, h), (200, 150));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe_reader<R: std::io::Read>(reader: R) -> Result<(ImageFormat, usize, usize), Error> {
    read_steps(reader, probe_step)
}

/// The read loop behind [`probe_reader`] and [`probe_header_reader`]:
/// feed `step` the prefix read so far until it answers.
fn read_steps<R: std::io::Read, T>(
    mut reader: R,
    step: impl Fn(&[u8], bool) -> ProbeStep<T>,
) -> Result<T, Error> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut eof = false;
    loop {
        match step(&buf, eof) {
            ProbeStep::Done(result) => return result,
            ProbeStep::Read(want) => {
                let missing = (want - buf.len()) as u64;
                // A read failure is the source's, never bad image data,
                // so it is classified apart from the parser's errors.
                reader
                    .by_ref()
                    .take(missing)
                    .read_to_end(&mut buf)
                    .map_err(Error::source_read)?;
                eof = buf.len() < want;
            }
        }
    }
}

/// What [`probe_step`] (or [`probe_header_step`], with `T` =
/// [`Header`]) needs next.
#[derive(Debug)]
pub enum ProbeStep<T = (ImageFormat, usize, usize)> {
    /// The answer: [`probe`]'s (or [`probe_header`]'s) on the whole
    /// source.
    Done(Result<T, Error>),
    /// Read on until the prefix holds this many bytes or the source
    /// ends, then call [`probe_step`] again with all of it.
    /// `usize::MAX` means read to the end.
    Read(usize),
}

/// One step of [`probe_reader`], for a caller that does its own reads:
/// an event loop, or a host language whose I/O must not run under
/// these frames (the Ruby gem's in-process probe). Start with an empty
/// `prefix`, read what [`ProbeStep::Read`] asks for, and call again
/// with everything read so far, `eof` once the source has ended. The
/// answer and the bytes read are exactly [`probe_reader`]'s.
///
/// ```
/// use oximg::pipeline::{self, ProbeStep};
///
/// let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rgb.png"))?;
/// let mut prefix: &[u8] = &[];
/// let answer = loop {
///     match pipeline::probe_step(prefix, prefix.len() == bytes.len()) {
///         ProbeStep::Done(result) => break result?,
///         ProbeStep::Read(want) => prefix = &bytes[..want.min(bytes.len())],
///     }
/// };
/// assert_eq!((answer.1, answer.2), (200, 150));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe_step(prefix: &[u8], eof: bool) -> ProbeStep {
    // A prefix's AVIF answer is not final: an ISOBMFF box of size 0
    // runs to EOF, so bytes past the prefix can still break the walk
    // `probe` makes over the whole file. The dimensions sit in item
    // data `iloc` points at, usually the bulk of the file, so reading
    // the rest costs little.
    step_with(prefix, eof, probe_inner, |&(format, ..), _| {
        format == ImageFormat::Avif
    })
}

/// One step of a prefix-driven header read: the answer of `inner` once
/// the prefix holds it, else how much to read on. `read_on` names the
/// answers a prefix cannot settle, which are then read through EOF.
fn step_with<T>(
    prefix: &[u8],
    eof: bool,
    inner: impl Fn(&[u8]) -> Result<T>,
    read_on: impl Fn(&T, &[u8]) -> bool,
) -> ProbeStep<T> {
    if !eof && prefix.len() < PROBE_FIRST_READ {
        return ProbeStep::Read(PROBE_FIRST_READ);
    }
    match inner(prefix) {
        Err(_) if !eof => ProbeStep::Read(prefix.len().saturating_mul(2)),
        Ok(answer) if !eof && read_on(&answer, prefix) => ProbeStep::Read(usize::MAX),
        result => ProbeStep::Done(result.map_err(|e| Error::classify(e, false))),
    }
}

/// What a header read learns about a source: [`probe`]'s answer plus
/// the orientation the source asks to be displayed in.
///
/// `#[non_exhaustive]`: later releases may add fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Header {
    pub format: ImageFormat,
    /// Stored width, before any rotation: [`probe`]'s.
    pub width: usize,
    /// Stored height, before any rotation: [`probe`]'s.
    pub height: usize,
    /// The EXIF orientation, 1..=8: JPEG EXIF, PNG `eXIf`, WebP `EXIF`,
    /// AVIF `irot`/`imir` composed into the EXIF value. A missing or
    /// invalid tag is 1, by the same parser and rule `process` applies
    /// under auto-rotate (and `strip` keeps). GIF is always 1.
    pub orientation: u8,
}

impl Header {
    /// Width as displayed by a viewer that honors the orientation —
    /// and as `process` emits it with auto-rotate on (the default).
    /// Orientations 5–8 exchange the axes.
    pub fn display_width(&self) -> usize {
        if self.orientation >= 5 {
            self.height
        } else {
            self.width
        }
    }

    /// Height as displayed; see [`display_width`](Self::display_width).
    pub fn display_height(&self) -> usize {
        if self.orientation >= 5 {
            self.width
        } else {
            self.height
        }
    }
}

/// Like [`probe`], plus the source's orientation: what a caller needs
/// to lay out a stored-as-rotated image (one `strip` kept the tag on)
/// without decoding it. Unlike [`probe_display`], the answer does not
/// depend on `OXIMG_AUTO_ROTATE`: the orientation is the file's.
///
/// ```
/// use oximg::pipeline;
///
/// let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/photo.jpg"))?;
/// let h = pipeline::probe_header(&bytes)?;
/// assert_eq!((h.width, h.height, h.orientation), (200, 150, 1));
/// assert_eq!((h.display_width(), h.display_height()), (200, 150));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe_header(bytes: &[u8]) -> Result<Header, Error> {
    probe_header_inner(bytes).map_err(|e| Error::classify(e, false))
}

/// [`probe_header`] from a reader, reading as [`probe_reader`] does,
/// except where the orientation sits past the header: a WebP that flags
/// an `EXIF` chunk (which follows the image data) is read through EOF.
pub fn probe_header_reader<R: std::io::Read>(reader: R) -> Result<Header, Error> {
    read_steps(reader, probe_header_step)
}

/// [`probe_header_reader`] one step at a time, as [`probe_step`] is to
/// [`probe_reader`]. The answer and the bytes read are exactly
/// [`probe_header_reader`]'s.
pub fn probe_header_step(prefix: &[u8], eof: bool) -> ProbeStep<Header> {
    step_with(prefix, eof, probe_header_inner, |h, prefix| {
        h.format == ImageFormat::Avif || (h.format == ImageFormat::Webp && webp_flags_exif(prefix))
    })
}

/// [`probe_header_reader`] for a source that can seek, such as a file:
/// the same answer, read from the reader's current position. Where the
/// reader would read through EOF for a WebP's `EXIF` chunk, this one
/// walks the RIFF chunk headers instead and reads only what libwebp's
/// mux looks at, so the cost no longer grows with the image data.
pub fn probe_header_seek<R: std::io::Read + std::io::Seek>(mut reader: R) -> Result<Header, Error> {
    use std::io::Read as _;
    let start = reader.stream_position().map_err(Error::source_read)?;
    let mut buf = Vec::new();
    let mut eof = false;
    loop {
        match probe_header_step(&buf, eof) {
            ProbeStep::Done(result) => return result,
            ProbeStep::Read(usize::MAX) if webp_flags_exif(&buf) => {
                let sparse = webp_sparse(&mut reader, start, &buf).map_err(Error::source_read)?;
                return probe_header(&sparse);
            }
            ProbeStep::Read(want) => {
                let missing = (want - buf.len()) as u64;
                reader
                    .by_ref()
                    .take(missing)
                    .read_to_end(&mut buf)
                    .map_err(Error::source_read)?;
                eof = buf.len() < want;
            }
        }
    }
}

/// How much of an image chunk (`VP8 `, `VP8L`, `ALPH`) [`webp_sparse`]
/// reads. The mux reads a bitstream's first 10 bytes (`VP8GetInfo`) or
/// 5 (`VP8LGetInfo`) for its size, and `WebPGetFeatures` its frame
/// header; 4 KiB leaves a wide margin, and the equivalence tests pin it.
const WEBP_IMAGE_HEAD: u64 = 4 << 10;

/// The whole WebP as [`probe_header`] would read it, except the bulk of
/// its image data: a buffer of the source's full length holding
/// `prefix`, every chunk header, every non-image chunk body, and the
/// first [`WEBP_IMAGE_HEAD`] bytes of each image chunk, zero elsewhere.
/// The zeros are never read: chunk sizes are kept, so the mux walks the
/// same chunks it walks on the real bytes. The buffer is allocated
/// zeroed, which the allocator serves with untouched pages for a large
/// one, so its untouched part costs no memory traffic.
fn webp_sparse<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
    start: u64,
    prefix: &[u8],
) -> std::io::Result<Vec<u8>> {
    use std::io::SeekFrom;
    let end = reader.seek(SeekFrom::End(0))?;
    let len = usize::try_from(end.saturating_sub(start))
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::FileTooLarge))?;
    let mut buf = vec![0u8; len.max(prefix.len())];
    buf[..prefix.len()].copy_from_slice(prefix);
    let len = buf.len() as u64;
    let have = prefix.len() as u64;
    // Copy `[at, at + n)` of the source in, clamped to its end; what the
    // prefix holds is already there.
    let mut fill = |buf: &mut [u8], at: u64, n: u64| -> std::io::Result<()> {
        let from = at.max(have);
        let to = at.saturating_add(n).min(len);
        if from < to {
            reader.seek(SeekFrom::Start(start + from))?;
            reader.read_exact(&mut buf[from as usize..to as usize])?;
        }
        Ok(())
    };
    let le32 = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    // The mux walks no further than the RIFF header says.
    let limit = (u64::from(le32(&buf, 4)) + 8).min(len);
    let mut pos = 12u64;
    while pos + 8 <= limit {
        fill(&mut buf, pos, 8)?;
        let size = u64::from(le32(&buf, pos as usize + 4));
        let image = matches!(
            &buf[pos as usize..pos as usize + 4],
            b"VP8 " | b"VP8L" | b"ALPH"
        );
        let body = pos + 8;
        fill(
            &mut buf,
            body,
            if image {
                size.min(WEBP_IMAGE_HEAD)
            } else {
                size
            },
        )?;
        pos = body + size + (size & 1);
    }
    Ok(buf)
}

/// Whether a WebP's `VP8X` header flags an `EXIF` chunk. libwebp's mux,
/// which `process` reads the orientation through, refuses a file
/// carrying one unflagged, so only a flagged file has an orientation a
/// prefix can miss: the chunk follows the image data.
fn webp_flags_exif(bytes: &[u8]) -> bool {
    bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|f| f & 0x08 != 0)
}

fn probe_header_inner(bytes: &[u8]) -> Result<Header> {
    // A PNG's size and its eXIf come from one `read_info`: parsing the
    // header twice also inflated any iCCP profile twice, and doubled
    // the probe (0.66 -> 1.3 µs on a 4000x3000 PNG, M2 Max). The checks
    // ahead of it are `probe_inner`'s, so the errors stay `probe`'s.
    if bytes.len() >= 12 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let r = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .context("parse PNG")?;
        let info = r.info();
        let orientation = info
            .exif_metadata
            .as_ref()
            .and_then(|d| crate::meta::Orientation::from_exif_payload(d))
            .unwrap_or(crate::meta::Orientation::UPRIGHT);
        return Ok(Header {
            format: ImageFormat::Png,
            width: info.width as usize,
            height: info.height as usize,
            orientation: orientation.value(),
        });
    }
    let (format, width, height) = probe_inner(bytes)?;
    Ok(Header {
        format,
        width,
        height,
        orientation: peek_orientation(format, bytes).value(),
    })
}

/// Like [`probe`], but width/height are the **displayed** frame after
/// auto-rotate (EXIF/PNG eXIf/WebP EXIF/AVIF irot). Orientations 5–8
/// swap the axes relative to [`probe`]. When `OXIMG_AUTO_ROTATE=0`,
/// this is identical to [`probe`].
pub fn probe_display(bytes: &[u8]) -> Result<(ImageFormat, usize, usize), Error> {
    probe_display_with(bytes, crate::config::config().auto_rotate)
}

/// Like [`probe_display`], with an explicit auto-rotate flag instead of
/// the process `OXIMG_AUTO_ROTATE` snapshot. Control-plane oracles use
/// this so a spawned child's `--env OXIMG_AUTO_ROTATE` is honored.
pub fn probe_display_with(
    bytes: &[u8],
    auto_rotate: bool,
) -> Result<(ImageFormat, usize, usize), Error> {
    probe_display_inner(bytes, auto_rotate).map_err(|e| Error::classify(e, false))
}

fn probe_display_inner(bytes: &[u8], auto_rotate: bool) -> Result<(ImageFormat, usize, usize)> {
    if !auto_rotate {
        return probe_inner(bytes);
    }
    let h = probe_header_inner(bytes)?;
    Ok((h.format, h.display_width(), h.display_height()))
}

fn peek_orientation(fmt: ImageFormat, bytes: &[u8]) -> crate::meta::Orientation {
    use crate::meta::Orientation;
    match fmt {
        ImageFormat::Jpeg => {
            let mut prefix = Vec::new();
            crate::meta::scan_jpeg_meta(&mut std::io::Cursor::new(bytes), &mut prefix, false)
                .orientation
        }
        ImageFormat::Png => png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .ok()
            .and_then(|r| {
                r.info()
                    .exif_metadata
                    .as_ref()
                    .and_then(|d| Orientation::from_exif_payload(d))
            })
            .unwrap_or(Orientation::UPRIGHT),
        ImageFormat::Webp => webp_metadata(bytes, false, true)
            .1
            .and_then(|d| Orientation::from_exif_payload(&d))
            .unwrap_or(Orientation::UPRIGHT),
        ImageFormat::Avif => {
            #[cfg(feature = "avif")]
            {
                crate::avif::extract_orientation(bytes)
            }
            #[cfg(not(feature = "avif"))]
            {
                Orientation::UPRIGHT
            }
        }
        ImageFormat::Gif => Orientation::UPRIGHT,
    }
}

fn probe_inner(bytes: &[u8]) -> Result<(ImageFormat, usize, usize)> {
    let mut header = [0u8; 12];
    anyhow::ensure!(bytes.len() >= 12, "source too short");
    header.copy_from_slice(&bytes[..12]);
    let format = ImageFormat::sniff(&header).context("unsupported image format")?;
    match format {
        ImageFormat::Jpeg => {
            // The decoder reports fatal libjpeg errors by unwinding out
            // of its C error handler, so a malformed header is a panic,
            // not an Err — caught here so it classifies as undecodable
            // input (422) instead of taking the request, or under
            // panic=abort the process, down. Found by fuzzing: a
            // 4-component Adobe-marked JPEG whose SOF0 disagrees with
            // its component table panics inside jpeg_read_header.
            let (w, h) = crate::panic_guard::catch_unwind_as_error("JPEG header parse", || {
                Decompress::new_mem(bytes).map(|dec| dec.size())
            })?
            .context("parse JPEG")?;
            Ok((format, w, h))
        }
        ImageFormat::Png => {
            // `read_info` stops at the first IDAT, which is all a
            // header read needs. Pulling a row on top of it inflated
            // pixel data for nothing: 85–98% of a PNG probe's time
            // (1 µs → 6–83 µs on the fixtures on an Apple M2 Max,
            // 0.9 → 5–66 µs on a Ryzen 7 8745HS).
            let r = png::Decoder::new(std::io::Cursor::new(bytes))
                .read_info()
                .context("parse PNG")?;
            let info = r.info();
            Ok((format, info.width as usize, info.height as usize))
        }
        // SAFETY: a zeroed WebPBitstreamFeatures is a valid out-param (plain C data);
        // WebPGetFeatures reads at most `bytes.len()` bytes from the live slice and
        // writes only `features`. The status check also rejects libwebp's internal
        // ABI-version mismatch, so the fields are read only after a successful parse.
        ImageFormat::Webp => unsafe {
            use libwebp_sys as w;
            let mut features: w::WebPBitstreamFeatures = std::mem::zeroed();
            let status = w::WebPGetFeatures(bytes.as_ptr(), bytes.len(), &mut features);
            anyhow::ensure!(
                status == w::VP8StatusCode::VP8_STATUS_OK,
                "parse WebP header"
            );
            Ok((format, features.width as usize, features.height as usize))
        },
        ImageFormat::Gif => {
            let (w, h) = probe_gif(bytes)?;
            Ok((format, w, h))
        }
        #[cfg(feature = "avif")]
        ImageFormat::Avif => {
            let (w, h) = crate::avif::probe_avif(bytes)?;
            Ok((format, w, h))
        }
        #[cfg(not(feature = "avif"))]
        ImageFormat::Avif => anyhow::bail!("AVIF support is not enabled in this build"),
    }
}

/// What a source's animation is, for the formats that have one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Animation {
    /// Frames the container carries: for a source cut short (see
    /// [`SourceProbe::complete`]), the ones whose headers arrived.
    pub frames: usize,
    /// Total play time in milliseconds. For GIF this is the duration
    /// oximg would *emit*, not a verbatim sum: delays of 0 or 1
    /// centisecond are normalized (see `pipeline/gif.rs`).
    pub duration_ms: u64,
    /// Plays before stopping; 0 means forever. GIF counts the *repeats*
    /// after the first play instead, so this — like `duration_ms` — is
    /// what oximg would emit: a GIF asking for 3 repeats reports 4.
    pub loop_count: u32,
    /// The figure `OXIMG_MAX_ANIM_DECODE_WORK` is compared against: the
    /// sum over every source frame of max(logical screen area, frame
    /// rectangle area), in pixels (#187). `None` for a format that
    /// budget does not price — an animated WebP, which is served by its
    /// first frame and never decoded as an animation.
    pub decode_work: Option<u64>,
}

/// What one walk over a whole source finds: its animation summary, and
/// whether the file is structurally whole. See [`probe_source`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceProbe {
    /// As [`probe_animation`] answers.
    pub animation: Option<Animation>,
    /// Whether the whole file arrived (#191), for the formats whose walk
    /// can tell; `None` for the rest (JPEG, PNG, AVIF), meaning "not
    /// checked", never "whole".
    ///
    /// - GIF: the block walk reached the trailer (`0x3B`), having seen
    ///   at least one frame, instead of ending at a parse error —
    ///   truncation or garbage alike.
    /// - WebP: every byte the RIFF header declares is present and parses
    ///   (libwebp's `WEBP_DEMUX_DONE`).
    ///
    /// Structural only: no pixel is decoded, so `true` does not promise
    /// the LZW or VP8 data decodes. It is reported whether or not the
    /// source is animated, because the commonest damaged upload — a GIF
    /// cut inside its first frame — has no animation summary at all and
    /// otherwise reads as a healthy still, which the server then answers
    /// with a 422. Reporting only: budgets still price what arrived.
    pub complete: Option<bool>,
}

/// Animation summary and completeness from one walk over the whole
/// source — block headers for GIF, the RIFF chunk table for WebP, no
/// pixel decoded. [`probe_animation`] is this, less `complete`.
///
/// # Examples
///
/// ```
/// use oximg::pipeline;
///
/// let fixture = |name: &str| {
///     std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR")))
/// };
/// let gif = fixture("anim.gif")?;
/// let whole = pipeline::probe_source(&gif)?;
/// assert_eq!(whole.animation.map(|a| a.frames), Some(3));
/// assert_eq!(whole.complete, Some(true));
///
/// // Cut short, it reports the frames that arrived, and says so.
/// let cut = pipeline::probe_source(&gif[..gif.len() - 1])?;
/// assert_eq!((cut.animation.map(|a| a.frames), cut.complete), (Some(3), Some(false)));
///
/// // A still is checked too; a JPEG is not checked at all.
/// let still = fixture("still.gif")?;
/// assert_eq!(pipeline::probe_source(&still[..600])?.complete, Some(false));
/// assert_eq!(pipeline::probe_source(&fixture("photo.jpg")?)?.complete, None);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe_source(bytes: &[u8]) -> Result<SourceProbe, Error> {
    probe_source_inner(bytes).map_err(|e| Error::classify(e, false))
}

/// Animation summary from headers alone, the companion to [`probe`]:
/// the frame count and duration that the `OXIMG_MAX_ANIM_*` budgets are
/// spent against, so what a request will cost is inspectable before it
/// is served. Whether the source arrived whole is [`probe_source`].
///
/// `None` means "no animation here": a GIF with a single frame, a WebP
/// with no `ANIM` chunk (or cut before its first frame), or any other
/// format — including an AVIF image sequence, which this build decodes
/// as a still and so does not report.
///
/// # Examples
///
/// ```
/// use oximg::pipeline;
///
/// let bytes = std::fs::read(concat!(
///     env!("CARGO_MANIFEST_DIR"),
///     "/tests/fixtures/anim.gif"
/// ))?;
/// let anim = pipeline::probe_animation(&bytes)?.expect("three frames");
/// assert_eq!((anim.frames, anim.duration_ms), (3, 1500));
/// assert_eq!(anim.loop_count, 0, "loops forever");
/// // Three full-canvas frames of 120x90.
/// assert_eq!(anim.decode_work, Some(3 * 120 * 90));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn probe_animation(bytes: &[u8]) -> Result<Option<Animation>, Error> {
    probe_source(bytes).map(|s| s.animation)
}

fn probe_source_inner(bytes: &[u8]) -> Result<SourceProbe> {
    let mut header = [0u8; 12];
    anyhow::ensure!(bytes.len() >= 12, "source too short");
    header.copy_from_slice(&bytes[..12]);
    let format = ImageFormat::sniff(&header).context("unsupported image format")?;
    match format {
        ImageFormat::Gif => {
            let scan = scan_gif(bytes)?;
            Ok(SourceProbe {
                animation: (scan.frames > 1).then_some(Animation {
                    frames: scan.frames,
                    duration_ms: scan.duration_ms,
                    loop_count: scan.loop_count,
                    decode_work: Some(scan.decode_work),
                }),
                // A trailer with no frame before it is a well-formed
                // file with no image in it, which nothing can serve.
                complete: Some(scan.complete && scan.frames > 0),
            })
        }
        ImageFormat::Webp => {
            let (animation, complete) = webp_scan(bytes);
            Ok(SourceProbe {
                animation,
                complete: Some(complete),
            })
        }
        _ => Ok(SourceProbe {
            animation: None,
            complete: None,
        }),
    }
}

/// Resize + re-encode a source held in memory: sniff the format by
/// magic bytes, fit within the [`Params`] box (never enlarging), and
/// encode in `p.output` (defaulting to the source's own format).
///
/// # Examples
///
/// ```
/// use oximg::pipeline::{self, ImageFormat, Params};
///
/// let src = std::fs::read(concat!(
///     env!("CARGO_MANIFEST_DIR"),
///     "/tests/fixtures/photo.jpg"
/// ))?;
/// // Fit a 200x150 JPEG within 64x64 and transcode to WebP.
/// let p = Params {
///     max_width: 64,
///     max_height: 64,
///     output: Some(ImageFormat::Webp),
///     ..Params::default()
/// };
/// let (bytes, format) = pipeline::process(&src, &p)?;
/// assert_eq!(format, ImageFormat::Webp);
/// let (_, w, h) = pipeline::probe(&bytes)?;
/// assert_eq!((w, h), (64, 48), "aspect preserved inside the box");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn process(bytes: &[u8], p: &Params) -> Result<(Vec<u8>, ImageFormat), Error> {
    check_params(p)?;
    // The slice is its own `BufRead`: every `fill_buf` hands the
    // decoder all of the remaining source, with no copy. libjpeg's
    // Huffman fast path needs a few KB buffered past the cursor, so
    // an 8 KiB `BufReader` here sent part of every refill down the
    // slow path.
    process_reader(bytes, p, bytes.len()).map_err(|e| Error::classify(e, false))
}

/// Sniff the source format, then resize + re-encode in the target
/// format (`p.output`, defaulting to the source's own). JPEG keeps its
/// fully streaming decode path; PNG streams through the png crate; WebP
/// requires the whole compressed source in memory (libwebp has no
/// incremental one-shot API). Decode-side optimizations (DCT
/// shrink-on-load, WebP decode-scaler) are per-source and stay active
/// for every target.
///
/// `held_source_bytes` is the compressed source the *caller* keeps
/// resident for the duration of the call — `bytes.len()` for the
/// in-memory entry point, zero for the streaming ones. It feeds the
/// decoded-bytes estimate: a buffered remote source is exactly as
/// resident as `srcbuf`, and omitting it would under-estimate in the
/// direction that gets a container OOM-killed (issue #22).
fn process_reader<R: std::io::BufRead>(
    mut reader: R,
    p: &Params,
    held_source_bytes: usize,
) -> Result<(Vec<u8>, ImageFormat)> {
    let mut header = [0u8; 12];
    std::io::Read::read_exact(&mut reader, &mut header).context("source too short")?;
    let format = ImageFormat::sniff(&header).context("unsupported image format")?;
    let target = p.output.unwrap_or_else(|| default_target(format));
    // Every knob resolves here, once (override > env > default); the
    // stages below read plain data and never consult the environment.
    // The output format's own dimension ceiling is one more constraint
    // on the same fit box, so fold it in before any decode work: the
    // resize then lands inside it in one pass, with the aspect ratio
    // preserved. Without this, a tall source encoded to WebP failed at
    // the encoder (issue #14) — a 500 for a request the format simply
    // cannot express at the asked-for size.
    let p = &clamp_to_format(Resolved::new(p), target);
    // Fail before decode work; the HTTP layer rejects earlier still,
    // this covers library callers.
    #[cfg(not(feature = "avif"))]
    anyhow::ensure!(
        target != ImageFormat::Avif,
        "AVIF support is not enabled in this build"
    );
    // Same treatment for the format that decodes but never encodes:
    // `ImageFormat::Gif` is public, so a library caller can name it as
    // an output even though no URL token can. Refusing here makes it a
    // clean 422 instead of a 500 from the encoder's backstop arm.
    anyhow::ensure!(
        target != ImageFormat::Gif,
        "GIF output is not supported (GIF is a decode-only format here)"
    );
    let reader = std::io::Read::chain(&header[..], reader);

    let _active = ActiveGuard::enter();
    SCRATCH.with(|s| {
        let s = &mut *s.borrow_mut();
        s.held_source_bytes = held_source_bytes;
        s.reclaim_handed_frame();
        let out = match format {
            // The whole JPEG decode is unwind-guarded, not just the
            // header parse: libjpeg signals fatal errors (bogus
            // Huffman tables, corrupt scan data) by unwinding out of
            // the decoder's C error handler at whichever stage hits them,
            // and every one of them is undecodable client input.
            ImageFormat::Jpeg => crate::panic_guard::catch_unwind_as_error("JPEG decode", || {
                jpeg::process_jpeg(s, reader, target, p)
            })??,
            ImageFormat::Png => process_png(s, reader, target, p)?,
            ImageFormat::Webp => process_webp(s, reader, target, p)?,
            ImageFormat::Gif => process_gif(s, reader, target, p)?,
            #[cfg(feature = "avif")]
            ImageFormat::Avif => process_avif(s, reader, target, p)?,
            #[cfg(not(feature = "avif"))]
            ImageFormat::Avif => anyhow::bail!("AVIF support is not enabled in this build"),
        };
        Ok((out, target))
    })
}

/// Streaming variant: decode straight from the file instead of buffering
/// the whole JPEG on the heap. For large sources (10MB+) under high
/// concurrency this saves concurrency x file-size of resident memory;
/// entropy decoding is a sequential read anyway, so the page cache
/// serves it fine.
pub fn process_path(path: &std::path::Path, p: &Params) -> Result<(Vec<u8>, ImageFormat), Error> {
    check_params(p)?;
    let inner = || -> Result<(Vec<u8>, ImageFormat)> {
        let file = std::fs::File::open(path).context("open source")?;
        process_reader(std::io::BufReader::new(file), p, 0)
    };
    inner().map_err(|e| Error::classify(e, false))
}

#[cfg(feature = "server")]
fn max_source_bytes() -> u64 {
    crate::config::config().max_source_bytes
}

/// Lifetime count of upstream fetch retries. A plain counter the
/// server's /metrics page reads — the library keeps no other metrics
/// state, and a retry that goes unobserved hides exactly the flakiness
/// an operator needs to see (issue #11: the pre-retry version of that
/// flakiness was a production rollback).
#[cfg(feature = "server")]
static UPSTREAM_RETRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "server")]
pub fn upstream_retry_count() -> u64 {
    UPSTREAM_RETRIES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Marker attached (as anyhow context) to failures that are the
/// server's fault — encoding, worker infrastructure — as opposed to
/// undecodable client input. Consumed by [`Error::classify`] into
/// [`ErrorKind::Internal`]; not part of the public surface.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ServerFault;

impl std::fmt::Display for ServerFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("internal image-processing error")
    }
}

/// Marker for a source key the origin can never serve: past the
/// store's key-length limit, or refused as a malformed request
/// (400/414). Consumed by [`Error::classify`] into
/// [`ErrorKind::SourceRejected`]; not part of the public surface.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SourceRejected;

impl std::fmt::Display for SourceRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("source key rejected")
    }
}

/// Marker for remote-origin failures (transport errors, non-404 error
/// statuses): the client's request was fine, the upstream wasn't.
/// Consumed by [`Error::classify`] into [`ErrorKind::Upstream`]; not
/// part of the public surface. (Produced on the remote-source path,
/// but classification must see the type on every build, so it is not
/// feature-gated.)
#[derive(Debug, Clone, Copy)]
pub(crate) struct UpstreamFault;

impl std::fmt::Display for UpstreamFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("upstream image fetch failed")
    }
}

/// The shared async HTTP client — one client, and therefore one
/// connection pool, for the async server paths and the sync embedder
/// wrappers alike. reqwest over rustls with h2 enabled: against an
/// h2-speaking origin (GCS, most CDNs) every concurrent fetch
/// multiplexes over a single connection, which retires the
/// connection-churn cost the permit-lab churn cell measured; against
/// HTTP/1.1 origins the pool keeps idle connections per host without
/// ureq 3.3's 3-per-host ceiling (whose idle-age check was also a no-op).
/// no-op: `age()` computed `now - now`).
#[cfg(feature = "server")]
fn fetch_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let cfg = crate::config::config();
        reqwest::Client::builder()
            // The whole-fetch deadline — connect through the last body
            // byte — bounds how long a stalled origin can hold a fetch
            // slot (and its buffer); the connect timeout separates
            // "origin unreachable" from "origin slow" without waiting
            // out the full budget.
            .timeout(std::time::Duration::from_secs(cfg.upstream_timeout))
            .connect_timeout(std::time::Duration::from_secs(cfg.upstream_connect_timeout))
            // No redirects: the operator points OXIMG_SOURCE_BASE_URL
            // at the right place, and an origin that can be induced to
            // redirect (e.g. object-store website endpoints honoring
            // user-settable redirect metadata) must not turn this
            // fetcher into an SSRF proxy.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("construct the HTTP client")
    })
}

/// Timeouts get their own io shape so [`Error::classify`] files them
/// as [`ErrorKind::UpstreamTimeout`]; everything else at send time is
/// the upstream's fault (statuses never appear here — with redirects
/// off, every response returns Ok and is judged by `refuse_status`).
#[cfg(feature = "server")]
fn map_send_err(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        anyhow::Error::new(std::io::Error::new(std::io::ErrorKind::TimedOut, e))
    } else {
        anyhow::Error::new(e)
            .context("fetch source")
            .context(UpstreamFault)
    }
}

/// The status table, unchanged from the ureq implementation: 404
/// passes through, 400/414 is the origin refusing the request itself
/// (the requester's fault — issue #13), redirects are refused, and
/// any other non-success indicts the origin.
#[cfg(feature = "server")]
fn refuse_status(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.as_u16() == 404 {
        return Err(anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "source returned 404",
        )));
    }
    if matches!(status.as_u16(), 400 | 414) {
        return Err(
            anyhow::anyhow!("origin rejected the request ({status})").context(SourceRejected)
        );
    }
    if status.is_redirection() {
        return Err(
            anyhow::anyhow!("origin answered {status} (redirects are not followed)")
                .context(UpstreamFault),
        );
    }
    if !status.is_success() {
        return Err(anyhow::anyhow!("origin answered {status}")
            .context("fetch source")
            .context(UpstreamFault));
    }
    Ok(resp)
}

/// One retry on connection-level transients: a GET is idempotent and
/// no response bytes have been consumed yet, so retrying here is safe
/// — and it is the difference between "a network blip" and "a broken
/// image at the CDN" (issue #11, a production rollback). Timeouts are
/// excluded (the deadline budget is already spent, and doubling the
/// hold is worse than failing); origin answers are never errors here,
/// so a status can never be retried by accident.
#[cfg(feature = "server")]
async fn fetch_head_async(url: &str) -> Result<reqwest::Response> {
    let resp = match fetch_client().get(url).send().await {
        Ok(r) => r,
        Err(e) if !e.is_timeout() && (e.is_connect() || e.is_request()) => {
            UPSTREAM_RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            fetch_client().get(url).send().await.map_err(map_send_err)?
        }
        Err(e) => return Err(map_send_err(e)),
    };
    refuse_status(resp)
}

/// The buffered tail: refuse an over-cap Content-Length before
/// reading a byte, then accumulate the body under the same cap (the
/// count is what catches chunked or lying origins — exactly-cap-sized
/// sources are fine). Mid-body timeouts keep their io shape for
/// classification; other body failures indict the origin.
#[cfg(feature = "server")]
async fn buffer_body_async(mut resp: reqwest::Response) -> Result<Vec<u8>> {
    let cap = max_source_bytes();
    if let Some(len) = resp.content_length()
        && len > cap
    {
        return Err(anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!("source is {len} bytes, over the {cap}-byte limit"),
        )));
    }
    let map_body_err = |e: reqwest::Error| {
        if e.is_timeout() {
            anyhow::Error::new(std::io::Error::new(std::io::ErrorKind::TimedOut, e))
        } else {
            anyhow::Error::new(e)
                .context("read source body")
                .context(UpstreamFault)
        }
    };
    // The declared size is already checked against the cap, so a
    // well-behaved origin costs one allocation; chunked origins grow.
    let mut buf =
        Vec::with_capacity(usize::try_from(resp.content_length().unwrap_or(0)).unwrap_or(0));
    while let Some(chunk) = resp.chunk().await.map_err(map_body_err)? {
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > cap {
            return Err(anyhow::Error::new(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "source exceeds OXIMG_MAX_SOURCE_BYTES",
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Async buffered fetch: [`fetch_url`] for callers already inside a
/// runtime — the server awaits this directly, so a fetch occupies no
/// thread at all while it waits. Requires the `server` feature.
#[cfg(feature = "server")]
pub async fn fetch_url_async(url: &str) -> Result<Vec<u8>, Error> {
    let inner = async { buffer_body_async(fetch_head_async(url).await?).await };
    fetch_with_deadline(inner)
        .await
        .map_err(|e| Error::classify(e, true))
}

/// One budget for credentials, all attempts, backoff and the complete body.
/// reqwest's own timeout starts afresh on every send; the outer deadline
/// makes OXIMG_UPSTREAM_TIMEOUT a whole-fetch limit for every transport.
#[cfg(feature = "server")]
async fn fetch_with_deadline<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(
        std::time::Duration::from_secs(crate::config::config().upstream_timeout),
        future,
    )
    .await
    .map_err(|_| {
        anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "source fetch exceeded OXIMG_UPSTREAM_TIMEOUT (including retries and body)",
        ))
    })?
}

/// Run a fetch future to completion from sync code, from any thread —
/// including a tokio worker, where `Runtime::block_on` would panic:
/// the future runs on one dedicated background runtime thread and the
/// caller blocks on a channel. The dedicated runtime drives I/O only
/// (fetches are network-bound); CPU work never lands here.
#[cfg(feature = "server")]
fn block_on_fetch<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    static HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();
    let handle = HANDLE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("oximg-fetch".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build the fetch runtime");
                let _ = tx.send(rt.handle().clone());
                rt.block_on(std::future::pending::<()>());
            })
            .expect("spawn the fetch runtime thread");
        rx.recv().expect("fetch runtime failed to start")
    });
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv().expect("fetch task dropped without a result")
}

/// Remote-source variant: fetch `url` whole (bounded by
/// `OXIMG_MAX_SOURCE_BYTES`), then decode from the buffer — the same
/// two steps as [`fetch_url`] + [`process`], packaged for callers that
/// want one call. Requires the `server` feature (the HTTP client
/// stack).
#[cfg(feature = "server")]
pub fn process_url(url: &str, p: &Params) -> Result<(Vec<u8>, ImageFormat), Error> {
    check_params(p)?;
    let bytes = fetch_url(url)?;
    process(&bytes, p)
}

/// GCS-source variant (`gs://` mode): fetch `key` from `bucket` with
/// GCP-attached credentials into a bounded buffer, then decode — same
/// contract as [`process_url`]. `key` must already be percent-encoded
/// segment-wise. Requires the `server` feature.
#[cfg(feature = "server")]
pub fn process_gcs(bucket: &str, key: &str, p: &Params) -> Result<(Vec<u8>, ImageFormat), Error> {
    check_params(p)?;
    let bytes = fetch_gcs(bucket, key)?;
    process(&bytes, p)
}

/// Async buffered GCS fetch: [`fetch_gcs`] for callers already inside
/// a runtime — the server awaits this directly. Requires the `server`
/// feature.
#[cfg(feature = "server")]
pub async fn fetch_gcs_async(bucket: &str, key: &str) -> Result<Vec<u8>, Error> {
    let inner = async { buffer_body_async(gcs::fetch(bucket, key).await?).await };
    fetch_with_deadline(inner)
        .await
        .map_err(|e| Error::classify(e, true))
}

/// Startup credential probe for the `gs://` mode — the server calls
/// this at boot so a missing metadata server refuses to start instead
/// of failing on the first cache miss.
#[cfg(feature = "server")]
pub fn gcs_startup() -> Result<(), String> {
    gcs::startup()
}

/// S3-source variant (`s3://` mode): fetch `key` from `bucket` with
/// static AWS keys from the environment into a bounded buffer, then
/// decode. Same contract as [`process_url`]. `key` must already be
/// percent-encoded segment-wise. Requires the `server` feature.
#[cfg(feature = "server")]
pub fn process_s3(bucket: &str, key: &str, p: &Params) -> Result<(Vec<u8>, ImageFormat), Error> {
    check_params(p)?;
    let bytes = fetch_s3(bucket, key)?;
    process(&bytes, p)
}

/// Async buffered S3 fetch: [`fetch_s3`] for callers already inside a
/// runtime. The server awaits this directly. Requires the `server`
/// feature.
#[cfg(feature = "server")]
pub async fn fetch_s3_async(bucket: &str, key: &str) -> Result<Vec<u8>, Error> {
    let inner = async { buffer_body_async(s3::fetch(bucket, key).await?).await };
    fetch_with_deadline(inner)
        .await
        .map_err(|e| Error::classify(e, true))
}

/// Startup probe for the `s3://` mode. Rejects confirmed configuration
/// and transport errors. Ambiguous `AccessDenied` only warns, so success
/// does not guarantee object readability. `prefix` is the key prefix from
/// `OXIMG_SOURCE_BASE_URL`; the probe stays within it and the key byte limit.
#[cfg(feature = "server")]
pub fn s3_startup(bucket: &str, prefix: Option<&str>) -> Result<(), String> {
    s3::startup(bucket, prefix)
}

/// Buffered remote fetch: download `url` whole, bounded by
/// `OXIMG_MAX_SOURCE_BYTES`, and return the bytes without decoding
/// anything. The split from [`process`] exists so a caller can put
/// the network wait and the CPU work under different concurrency
/// bounds (issue #22: the server buffers first, then takes a CPU
/// permit). Sync bridge over [`fetch_url_async`]; the whole fetch is
/// recorded for [`last_fetch_seconds`]. Requires the `server` feature.
#[cfg(feature = "server")]
pub fn fetch_url(url: &str) -> Result<Vec<u8>, Error> {
    clear_fetch_time();
    let t0 = crate::clock::Instant::now();
    let owned = url.to_string();
    let result = block_on_fetch(async move { fetch_url_async(&owned).await });
    record_fetch_time(t0.elapsed().as_secs_f64());
    result
}

/// Buffered GCS fetch: [`fetch_url`]'s contract for the `gs://` mode —
/// authenticated via GCP-attached credentials, same caps and
/// classification as [`process_gcs`]. `key` must already be
/// percent-encoded segment-wise. Sync bridge over
/// [`fetch_gcs_async`]. Requires the `server` feature.
#[cfg(feature = "server")]
pub fn fetch_gcs(bucket: &str, key: &str) -> Result<Vec<u8>, Error> {
    clear_fetch_time();
    let t0 = crate::clock::Instant::now();
    let (bucket, key) = (bucket.to_string(), key.to_string());
    let result = block_on_fetch(async move { fetch_gcs_async(&bucket, &key).await });
    record_fetch_time(t0.elapsed().as_secs_f64());
    result
}

/// Buffered S3 fetch: [`fetch_url`]'s contract for the `s3://` mode,
/// signed with static AWS keys, with the same caps and classification
/// as [`process_s3`]. `key` must already be percent-encoded
/// segment-wise. Sync bridge over [`fetch_s3_async`]. Requires the
/// `server` feature.
#[cfg(feature = "server")]
pub fn fetch_s3(bucket: &str, key: &str) -> Result<Vec<u8>, Error> {
    clear_fetch_time();
    let t0 = crate::clock::Instant::now();
    let (bucket, key) = (bucket.to_string(), key.to_string());
    let result = block_on_fetch(async move { fetch_s3_async(&bucket, &key).await });
    record_fetch_time(t0.elapsed().as_secs_f64());
    result
}

thread_local! {
    // Per-blocking-pool-thread reusable work buffers: at 600 RPS this
    // removes ~4GB/s of malloc/free traffic (decode buffer, u16
    // intermediate image, Resizer internal temporaries).
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
}

#[derive(Default)]
struct Scratch {
    /// Compressed source bytes the *caller* holds resident for this
    /// request (a buffered remote source, or any `process(&bytes, ..)`
    /// input); zero on the streaming entry points. Carried here — set
    /// unconditionally by `process_reader` — so the per-format cost
    /// sites can count it without a new parameter on every decode
    /// path.
    held_source_bytes: usize,
    chunk8: Vec<u8>,
    src16: Vec<u16>,
    dst16: Vec<u16>,
    // Compressed source bytes for formats whose decoders need the whole
    // buffer (libwebp's one-shot API, GIF, AVIF). JPEG and PNG never
    // use this: they stream (PNG through `formats::ForwardOnly`).
    srcbuf: Vec<u8>,
    // Canvas snapshot for GIF's "restore to previous" disposal: the one
    // disposal method that needs a second canvas, so it stays empty
    // until a source actually asks for it.
    anim_prev: Vec<u8>,
    // Final RGB pixels also live in scratch: output sizes vary per request
    // (every distinct target width is a distinct allocation size), and that
    // churn is what the allocator retains across thread heaps.
    out8: Vec<u8>,
    resizer: Option<Resizer>,
    // 10-bit 4:2:0 planes for the fused AVIF path (converted during the
    // decode overlap; encode_avif_from_planes consumes them).
    #[cfg(feature = "avif")]
    y16: Vec<u16>,
    #[cfg(feature = "avif")]
    cb16: Vec<u16>,
    #[cfg(feature = "avif")]
    cr16: Vec<u16>,
}

impl Scratch {
    /// Run first by every entry point that borrows `SCRATCH`
    /// (`process_reader`, `decode_and_resize`). An exact-size request hands
    /// the decoded frame to `out8` (issue #129), leaving the frame-sized
    /// allocation there and a short one in `chunk8`; scratch is
    /// grow-only, so the next decode would allocate a second frame into
    /// `chunk8` while `out8` still keeps the last — two frames resident
    /// on every later request on the worker. The decoder fills `chunk8`
    /// first, so the larger allocation goes back to it. Both buffers
    /// are sized before every use, so their contents carry nothing.
    fn reclaim_handed_frame(&mut self) {
        if self.out8.capacity() > self.chunk8.capacity() {
            std::mem::swap(&mut self.out8, &mut self.chunk8);
        }
    }
}

/// Grow-only scratch access: ensures length without re-zeroing retained
/// bytes (a full-size memset per request on multi-megabyte buffers) and
/// returns the exactly-sized view. Callers must fully overwrite the
/// returned slice before reading it.
fn scratch_u16(buf: &mut Vec<u16>, len: usize) -> &mut [u16] {
    if buf.len() < len {
        buf.resize(len, 0);
    }
    &mut buf[..len]
}

/// See [`scratch_u16`].
fn scratch_u8(buf: &mut Vec<u8>, len: usize) -> &mut [u8] {
    if buf.len() < len {
        buf.resize(len, 0);
    }
    &mut buf[..len]
}

fn u16_as_bytes(buf: &[u16]) -> &[u8] {
    // SAFETY: the byte view covers exactly the memory of `buf` (len * 2 bytes,
    // one allocation), u8 needs no alignment, every u16 is valid as two u8s, and
    // the output lifetime is tied to the input borrow.
    unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 2) }
}

fn u16_as_bytes_mut(buf: &mut [u16]) -> &mut [u8] {
    // SAFETY: as in u16_as_bytes; additionally the &mut borrow makes this the
    // only live view of the memory, and any byte pattern written through it is
    // a valid [u16].
    unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len() * 2) }
}

/// Whether [`resize_bands`] hands this resize to fast_image_resize
/// rather than an in-tree kernel. It matters beyond speed: fir's
/// two-pass convolution holds a whole intermediate image (`src_w x
/// dst_h` for u8 pixels, `dst_w x src_h` for u16, summed across bands),
/// where pic-scale (single-threaded) and the AVX2/NEON kernels keep a
/// few rows. The decoded-bytes estimate prices that intermediate from
/// this same answer, so the dispatch and the estimate cannot drift.
pub(crate) fn resize_uses_fir(px: PixelType, threads: usize, dst_h: usize) -> bool {
    // Band-parallel: every band runs its own fir resizer.
    if threads > 1 && dst_h >= 2 * threads {
        return true;
    }
    if crate::config::config().fir_backend {
        return true;
    }
    #[cfg(target_arch = "x86_64")]
    return !(px == PixelType::U16x3
        || (px == PixelType::U16x4 && crate::resize_avx2::Avx2::available()));
    #[cfg(target_arch = "aarch64")]
    return !(matches!(px, PixelType::U16x3 | PixelType::U16x4)
        && std::arch::is_aarch64_feature_detected!("neon"));
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = px;
        true
    }
}

/// Whether [`resize_bands`] runs these arguments through the in-tree
/// row-streaming kernel ([`crate::resize_kernel::resize_u16`] over
/// [`fuse::FuseKernel`]). That driver only pushes source rows into a
/// [`crate::resize_kernel::StreamResize`], so a caller that can produce
/// the source row by row may stream it itself — same operations, same
/// bytes — without staging the whole frame. Read off
/// [`resize_uses_fir`] so the stream and the dispatch cannot disagree:
/// both architectures run the row kernel for U16x3 and U16x4 where the
/// CPU has it (an x86-64 without AVX2+FMA keeps pic-scale for U16x3,
/// full-frame), and band-parallel requests and the fir escape hatch
/// stay full-frame everywhere.
fn bands_use_stream_kernel(px: PixelType, threads: usize, dst_h: usize) -> bool {
    matches!(px, PixelType::U16x3 | PixelType::U16x4)
        && row_kernel_available()
        && !resize_uses_fir(px, threads, dst_h)
}

/// Bytes the row kernel allocates for one resize of this shape, as
/// [`crate::resize_kernel::StreamResize::resident_bytes`] sizes them; 0
/// where the kernel does not exist.
fn row_kernel_resident_bytes(
    (src_w, src_h): (usize, usize),
    (dst_w, dst_h): (usize, usize),
    channels: usize,
) -> u64 {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    return crate::resize_kernel::StreamResize::<fuse::FuseKernel>::resident_bytes(
        src_w, src_h, dst_w, dst_h, channels,
    );
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = (src_w, src_h, dst_w, dst_h, channels);
        0
    }
}

/// Whether this CPU has the in-tree SIMD row kernel.
fn row_kernel_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    return crate::resize_avx2::Avx2::available();
    #[cfg(target_arch = "aarch64")]
    return std::arch::is_aarch64_feature_detected!("neon");
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    false
}

/// Split dst into row bands; each thread does a coordinate-consistent
/// partial resize via fir's crop box. The crop only affects coordinate
/// mapping — kernel taps still sample the full src, so band seams match
/// the single-threaded output (verified by
/// tests::band_resize_matches_single_thread).
#[allow(clippy::too_many_arguments)]
fn resize_bands(
    src_bytes: &[u8],
    dec_w: usize,
    dec_h: usize,
    dst_bytes: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    px: PixelType,
    threads: usize,
    fallback: &mut Option<Resizer>,
) -> Result<()> {
    // The pipeline premultiplies before this call and unpremultiplies
    // after, so fir's own alpha multiply/divide pass must stay off: with
    // it, already-premultiplied colors get weighted by alpha a second
    // time inside the convolution.
    let opts = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);
    let src_view =
        fast_image_resize::images::ImageRef::new(dec_w as u32, dec_h as u32, src_bytes, px)?;

    if threads <= 1 || dst_h < 2 * threads {
        // x86-64 full-frame dispatch. The linear JPEG path no longer
        // arrives here (it streams through the AVX2 row kernel, serial
        // and fused alike); what remains is PNG/WebP/AVIF, sRGB mode,
        // band-parallel requests, and the fir escape hatch. Both U16x3
        // and U16x4 use the AVX2 row kernel, which runs the same f32
        // operations as aarch64's NEON one, so both architectures give
        // the same bytes (pinned by `row_kernel_is_bit_identical_across_
        // architectures`, issue #172), and a PNG can stream its rows
        // into it (issue #154). An x86-64 without
        // AVX2+FMA keeps pic-scale for U16x3.
        if !resize_uses_fir(px, threads, dst_h) {
            #[cfg(target_arch = "x86_64")]
            return if px == PixelType::U16x3 && !crate::resize_avx2::Avx2::available() {
                resize_u16x3_picscale(src_bytes, dec_w, dec_h, dst_bytes, dst_w, dst_h)
            } else {
                crate::resize_avx2::resize_u16_avx2(
                    src_bytes,
                    dec_w,
                    dec_h,
                    dst_bytes,
                    dst_w,
                    dst_h,
                    px.size() / 2,
                )
            };
            #[cfg(target_arch = "aarch64")]
            return crate::resize_neon::resize_u16_neon(
                src_bytes,
                dec_w,
                dec_h,
                dst_bytes,
                dst_w,
                dst_h,
                px.size() / 2,
            );
        }
        let mut dst_view = Image::from_slice_u8(dst_w as u32, dst_h as u32, dst_bytes, px)?;
        let resizer = fallback.get_or_insert_with(Resizer::new);
        resizer.resize(&src_view, &mut dst_view, &opts)?;
        return Ok(());
    }

    let row_bytes = dst_w * px.size();
    let rows_per = dst_h.div_ceil(threads);
    let sy = dec_h as f64 / dst_h as f64;
    std::thread::scope(|sc| -> Result<()> {
        let mut handles = Vec::new();
        for (i, band) in dst_bytes.chunks_mut(rows_per * row_bytes).enumerate() {
            let band_h = band.len() / row_bytes;
            let crop_top = (i * rows_per) as f64 * sy;
            // Independent products can put the last bottom one ulp past
            // dec_h (e.g. 150 -> 117 with four bands), which FIR rejects.
            let crop_h = (band_h as f64 * sy).min(dec_h as f64 - crop_top);
            let src_view = &src_view;
            handles.push(sc.spawn(move || -> Result<()> {
                let mut dst_view = Image::from_slice_u8(dst_w as u32, band_h as u32, band, px)?;
                Resizer::new().resize(
                    src_view,
                    &mut dst_view,
                    &opts.crop(0.0, crop_top, dec_w as f64, crop_h),
                )?;
                Ok(())
            }));
        }
        for h in handles {
            h.join().expect("resize band panicked")?;
        }
        Ok(())
    })
}

#[cfg(target_arch = "x86_64")]
fn resize_u16x3_picscale(
    src_bytes: &[u8],
    src_w: usize,
    src_h: usize,
    dst_bytes: &mut [u8],
    dst_w: usize,
    dst_h: usize,
) -> Result<()> {
    use pic_scale::{ImageStore, ImageStoreMut, ResamplingFunction, Scaler, ThreadingPolicy};
    // SAFETY: transmuting byte pairs to u16 is valid for every bit pattern;
    // align_to confines the view to the aligned middle, and the ensure! below
    // rejects any misaligned head/tail.
    let (pre, src16, post) = unsafe { src_bytes.align_to::<u16>() };
    anyhow::ensure!(pre.is_empty() && post.is_empty(), "unaligned u16 src");
    // SAFETY: same argument as the src view; the &mut slice guarantees exclusive
    // access and any u16 written back is valid as bytes.
    let (pre, dst16, post) = unsafe { dst_bytes.align_to_mut::<u16>() };
    anyhow::ensure!(pre.is_empty() && post.is_empty(), "unaligned u16 dst");
    let src_store = ImageStore::<u16, 3>::from_slice(src16, src_w, src_h)
        .map_err(|e| anyhow::anyhow!("pic-scale src: {e:?}"))?;
    let mut dst_store = ImageStoreMut::<u16, 3>::from_slice(dst16, dst_w, dst_h)
        .map_err(|e| anyhow::anyhow!("pic-scale dst: {e:?}"))?;
    dst_store.bit_depth = 16;
    let scaler =
        Scaler::new(ResamplingFunction::Lanczos3).set_threading_policy(ThreadingPolicy::Single);
    let plan = scaler
        .plan_rgb_resampling16(src_store.size(), dst_store.size(), 16)
        .map_err(|e| anyhow::anyhow!("pic-scale plan: {e:?}"))?;
    plan.resample(&src_store, &mut dst_store)
        .map_err(|e| anyhow::anyhow!("pic-scale resample: {e:?}"))?;
    Ok(())
}

/// Requests currently inside the pixel pipeline, all formats. Used as
/// the load signal for the overlap gate.
static ACTIVE_PIPELINES: AtomicUsize = AtomicUsize::new(0);

struct ActiveGuard;

impl ActiveGuard {
    fn enter() -> ActiveGuard {
        ACTIVE_PIPELINES.fetch_add(1, Ordering::Relaxed);
        ActiveGuard
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE_PIPELINES.fetch_sub(1, Ordering::Relaxed);
    }
}

fn logical_cpus() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    })
}

/// OXIMG_OVERLAP: "0" = never fuse, "1" = always fuse, default "auto"
/// = fuse while the machine has headroom. The serial path streams rows
/// through the same SIMD kernel the fused path uses, so a URL's bytes
/// are identical on either side of the gate on every architecture.
fn overlap_mode() -> u8 {
    static M: OnceLock<u8> = OnceLock::new();
    *M.get_or_init(|| match crate::config::var("OXIMG_OVERLAP").as_deref() {
        Some("0") => 0,
        Some("1") => 1,
        _ => 2,
    })
}

/// Fuse decode with resize+encode while the machine has headroom for
/// the second lane: each fused request runs two threads, so the auto
/// gate stops fusing once active requests exceed half the visible
/// CPUs. On a dedicated box fusing measured at or above serial
/// throughput at every concurrency on both Zen4 and SMT-less Apple
/// silicon — but when other CPU-hungry processes share the cores
/// (e.g. a co-located load generator, or a container cpuset shared
/// with a proxy), the extra threads regress throughput ~10%, so
/// saturation falls back to one core per request.
fn overlap_gate() -> bool {
    match overlap_mode() {
        0 => false,
        1 => true,
        _ => ACTIVE_PIPELINES.load(Ordering::Relaxed) * 2 <= logical_cpus(),
    }
}

/// Re-exposed for `bench/tools/resolve_bench.rs` only: one request's
/// full [`Resolved`] snapshot. Guards against resolution creep as
/// knobs are added — the baseline it was measured against (the old
/// per-stage resolver chain, 2.7-2.8ns) is recorded in this commit's
/// history.
#[cfg(feature = "bench-internals")]
#[doc(hidden)]
pub fn bench_resolve(p: &Params) -> impl Sized {
    Resolved::new(p)
}

/// Experimental animation measurement surface, not a supported encoding API.
#[cfg(feature = "bench-internals")]
#[doc(hidden)]
pub mod gif_bench;

/// Targets that can carry an ICC profile — all of them when the avif
/// feature is on (AVIF embeds via the container splice in
/// `avif::embed_icc`).
fn target_supports_icc(target: ImageFormat) -> bool {
    match target {
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Webp => true,
        // Never a target (no encoder), and GIF's palette has nowhere to
        // put a profile anyway.
        ImageFormat::Gif => false,
        #[cfg(feature = "avif")]
        ImageFormat::Avif => true,
        #[cfg(not(feature = "avif"))]
        ImageFormat::Avif => false,
    }
}

/// Profiles larger than this are dropped rather than copied into every
/// resized output (real-world profiles top out around 2-3MB for
/// LUT-based print profiles; web images carry a few KB). The JPEG scan
/// is bounded tighter still by `meta::SCAN_CAP`.
pub(crate) const ICC_CAP: usize = 4 * 1024 * 1024;

/// Reject a source whose decoded size exceeds OXIMG_MAX_SRC_PIXELS
/// *before* any pixel-sized allocation: compressed-size caps do not
/// bound decoded size — a ~2MB flat-color 50000x50000 PNG would
/// otherwise force a 7.5GB allocation.
/// What a decode is about to allocate, in bytes — the unit an operator
/// actually has a limit in.
///
/// Source pixels cannot be mapped to memory in this pipeline, because
/// the cost per pixel varies by more than an order of magnitude with
/// the source encoding (issue #17 measured 16x at *equal* pixel
/// counts, and the cheapest source in that corpus was the one a pixel
/// cap rejected first):
///
/// - Baseline JPEG decodes through DCT shrink-on-load, so its cost
///   tracks the **output** size — the cheapest path by far.
/// - Progressive JPEG forces libjpeg to buffer whole-image
///   coefficients at full source resolution, so its cost tracks the
///   **source** and barely moves with the requested output.
/// - CMYK/YCCK stages four channels instead of three.
/// - PNG and AVIF have no shrink-on-load: full frame, always.
///
/// The model follows the buffers the code actually holds at once:
/// the decoder's output frame, the linear-light resize input (the same
/// frame as u16), the output-side `dst16`+`out8`, progressive JPEG's
/// coefficient arrays, and the compressed source where a format needs
/// it whole. Field validation (issue #17 follow-up) put it 1.2-1.8x
/// above measured peaks across four real sources — deliberately on the
/// conservative side, because under-estimating is the direction that
/// gets a container OOM-killed while the cap reports itself satisfied.
/// The output encoder's buffers count too (issue #130): AVIF and
/// alpha WebP encodes were measured at up to 1.8x the estimate while
/// they were excluded.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DecodeCost {
    /// The decoder's own output buffer (`chunk8`): pixels it
    /// materializes (after any shrink-on-load) times bytes per staged
    /// pixel. Zero where the decode streams rows: the JPEG kernel and
    /// fallback paths, and the fused PNG path, which LUT-maps rows
    /// straight into `src16`.
    pub staged_bytes: u64,
    /// The full-frame resize's input side: the linear-light frame as
    /// u16 (`src16`), plus fast_image_resize's whole-image intermediate
    /// when the resize goes to fir (`resize_uses_fir`). Zero at exact
    /// size and on the streaming kernels.
    pub resize_input_bytes: u64,
    /// The output frame: `out8`, plus `dst16` when a full-frame linear
    /// resize produces it, plus a second `out8` where a rotation needs
    /// a fresh buffer to land in.
    pub output_bytes: u64,
    /// Whole-source buffering no output size reduces — progressive
    /// JPEG's coefficient arrays.
    pub whole_source_bytes: u64,
    /// The output encoder's own buffers (issue #130): progressive
    /// JPEG's coefficients, SVT-AV1's frames, libwebp's and png's
    /// working sets. Zero where the caller returns pixels unencoded.
    pub encode_bytes: u64,
    /// The compressed source held whole for the request: `srcbuf` for
    /// the buffered formats, plus any caller-held input buffer (a
    /// buffered remote source, or `process(&bytes, ..)`). The JPEG
    /// and PNG decoders stream, so on those paths only the caller's
    /// buffer — if any — contributes.
    pub compressed_bytes: u64,
}

impl DecodeCost {
    pub fn bytes(&self) -> u64 {
        self.staged_bytes
            .saturating_add(self.resize_input_bytes)
            .saturating_add(self.output_bytes)
            .saturating_add(self.whole_source_bytes)
            .saturating_add(self.encode_bytes)
            .saturating_add(self.compressed_bytes)
    }

    /// A path whose decoder materializes the whole `w x h` frame in
    /// `chunk8` at `channels` bytes per pixel.
    pub fn staged(w: usize, h: usize, channels: u64) -> Self {
        DecodeCost {
            staged_bytes: pixels_of(w, h).saturating_mul(channels),
            ..Default::default()
        }
    }

    /// A path whose decoder never holds a full frame of its own.
    pub fn streaming() -> Self {
        DecodeCost::default()
    }

    /// Output that streamed rows land in directly: `out8` alone. The
    /// JPEG kernel paths (serial and fused) and every exact-size path.
    /// The fused jpegli encode does not even hold that, but falls back
    /// to the serial path when its worker cannot start, so it is priced
    /// as that path.
    pub fn with_streamed_output(mut self, w: usize, h: usize, channels: u64) -> Self {
        self.output_bytes = pixels_of(w, h).saturating_mul(channels);
        self
    }

    /// A full-frame resize of a `src` frame to `dst`, as
    /// `resize_pixels_to` runs it (and the paths that mirror it: the
    /// fused PNG decode, the JPEG band/fir fallback). At exact size it
    /// holds nothing of its own: the decoded frame is handed to `out8`
    /// (issue #129; a rotation after it is
    /// [`Self::with_exact_size_rotation`]). Otherwise linear light adds
    /// `src16` and `dst16`, fir adds its intermediate image, and the
    /// in-tree row kernel, where it runs, its window tables, staging
    /// batch and ring.
    pub fn with_full_frame_resize(
        mut self,
        (src_w, src_h): (usize, usize),
        (dst_w, dst_h): (usize, usize),
        channels: u64,
        p: &Resolved,
    ) -> Self {
        let out8 = pixels_of(dst_w, dst_h).saturating_mul(channels);
        if (src_w, src_h) == (dst_w, dst_h) {
            self.output_bytes = 0;
            return self;
        }
        let (src16, dst16) = if p.linear_light {
            (
                pixels_of(src_w, src_h).saturating_mul(channels * 2),
                out8.saturating_mul(2),
            )
        } else {
            (0, 0)
        };
        let pixel = match (p.linear_light, channels) {
            (true, 4) => PixelType::U16x4,
            (true, _) => PixelType::U16x3,
            (false, 4) => PixelType::U8x4,
            (false, _) => PixelType::U8x3,
        };
        // fir runs u8 vertical-first (`src_w x dst_h`) and u16
        // horizontal-first (`dst_w x src_h`); across bands the
        // intermediates sum to the same.
        let fir = if resize_uses_fir(pixel, p.parallel, dst_h) {
            if p.linear_light {
                pixels_of(dst_w, src_h).saturating_mul(channels * 2)
            } else {
                pixels_of(src_w, dst_h).saturating_mul(channels)
            }
        } else {
            0
        };
        // Where the in-tree row kernel is the resize, its full-frame
        // driver is a stream like any other: window tables, staging
        // batch and ring, which a tall source squeezed to few rows makes
        // a padded row per source row of the window.
        let kernel = if p.linear_light && bands_use_stream_kernel(pixel, p.parallel, dst_h) {
            row_kernel_resident_bytes((src_w, src_h), (dst_w, dst_h), channels as usize)
        } else {
            0
        };
        self.resize_input_bytes = src16.saturating_add(fir).saturating_add(kernel);
        self.output_bytes = dst16.saturating_add(out8);
        self
    }

    /// The rotation after an exact-size [`Self::with_full_frame_resize`]:
    /// the hand-off leaves `chunk8` holding whatever `out8` held, often
    /// far short of a frame, and rotating into it grows it back to one.
    /// Resized frames rotate into a `chunk8` already at least that large.
    pub fn with_exact_size_rotation(
        self,
        src: (usize, usize),
        dst: (usize, usize),
        channels: u64,
        orientation: crate::meta::Orientation,
    ) -> Self {
        if src == dst && !orientation.is_upright() {
            self.with_extra_output_frame(dst.0, dst.1, channels)
        } else {
            self
        }
    }

    /// A second output frame next to `out8`: the rotation's destination
    /// on the JPEG paths whose `chunk8` held only row bands (the
    /// full-frame paths rotate into a `chunk8` already at least that
    /// large), or the Vec a pixel-returning caller is handed.
    pub fn with_extra_output_frame(mut self, w: usize, h: usize, channels: u64) -> Self {
        self.output_bytes = self
            .output_bytes
            .saturating_add(pixels_of(w, h).saturating_mul(channels));
        self
    }

    /// Progressive JPEG's whole-image coefficient arrays: full source
    /// resolution, one `JCOEF` (2 bytes) per sample per component.
    /// `MAX_SRC_PIXELS` explicitly could not see these, and field
    /// measurement confirmed they dominate such sources.
    pub fn with_progressive_coefficients(mut self, src_w: usize, src_h: usize, comps: u64) -> Self {
        self.whole_source_bytes = (src_w as u64)
            .saturating_mul(src_h as u64)
            .saturating_mul(comps)
            .saturating_mul(2);
        self
    }

    /// The compressed source held whole for this request — `srcbuf`
    /// and/or the caller's own input buffer (`Scratch::
    /// held_source_bytes`); callers sum the copies that are actually
    /// resident.
    pub fn with_compressed(mut self, bytes: usize) -> Self {
        self.compressed_bytes = bytes as u64;
        self
    }

    /// The encoder's buffers for a `w x h` `target` output
    /// ([`encode_cost`]); `None` for callers that return pixels.
    pub fn with_encode(
        mut self,
        target: Option<ImageFormat>,
        w: usize,
        h: usize,
        channels: u64,
        p: &Resolved,
    ) -> Self {
        self.encode_bytes = target.map_or(0, |t| encode_cost(t, w, h, channels, p));
        self
    }
}

fn pixels_of(w: usize, h: usize) -> u64 {
    (w as u64).saturating_mul(h as u64)
}

/// Histogram-able record of every decode's estimated cost, plus the
/// enforcement of `OXIMG_MAX_DECODED_BYTES`. Observability comes first
/// on purpose: an operator who cannot see the figure can only guess a
/// cap and learn from user reports (issue #17 — set three times, wrong
/// three times).
impl DecodeCost {
    /// The per-term breakdown, in the one place it is formatted. The
    /// terms are the point, not the total: they tell an operator
    /// whether a request is bounded by the source side (buy memory) or
    /// the output side (cap the requested width).
    fn report(&self, what: &str) -> String {
        format!(
            "{what} decode needs about {} bytes (staged {}, resize input {}, \
             output {}, whole-source {}, encode {}, compressed {})",
            self.bytes(),
            self.staged_bytes,
            self.resize_input_bytes,
            self.output_bytes,
            self.whole_source_bytes,
            self.encode_bytes,
            self.compressed_bytes,
        )
    }
}

thread_local! {
    /// The last decode's cost on this thread, so the caller — which is
    /// the only place that knows *which source* this was — can report
    /// it. Set on every request; formatted only if someone asks.
    static LAST_COST: std::cell::Cell<Option<(DecodeCost, &'static str)>> =
        const { std::cell::Cell::new(None) };
}

/// The last decode's per-term report, if its estimate exceeded
/// `OXIMG_LOG_DECODED_BYTES_ABOVE`. `None` when the knob is unset, when
/// the estimate is under it, or when no decode has run on this thread.
///
/// This exists because the cap can only ever name what it *rejects*
/// (issue #19): the histogram counts an expensive request without
/// identifying it, and a cap high enough to be safe names nothing at
/// all. Reporting without refusing is how a deployment learns its own
/// corpus before choosing a limit.
pub fn decode_report_above_threshold() -> Option<String> {
    let threshold = crate::config::config().log_decoded_bytes_above?;
    let (cost, what) = LAST_COST.get()?;
    (cost.bytes() > threshold).then(|| cost.report(what))
}

pub(crate) fn check_decoded_bytes(cost: DecodeCost, what: &'static str) -> Result<()> {
    let bytes = cost.bytes();
    record_decoded_bytes(bytes);
    LAST_COST.set(Some((cost, what)));
    let Some(cap) = crate::config::config().max_decoded_bytes else {
        return Ok(());
    };
    if bytes > cap {
        // FileTooLarge like the other caps, so this classifies as
        // ErrorKind::SourceTooLarge (HTTP 413) on the same terms.
        anyhow::bail!(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!(
                "{}, over the OXIMG_MAX_DECODED_BYTES limit ({cap})",
                cost.report(what)
            ),
        ));
    }
    Ok(())
}

#[cfg(feature = "server")]
thread_local! {
    /// Seconds spent getting a remote source's response *head* on this
    /// thread — connect, request, TTFB, plus any retry wait or token
    /// refresh. Set by the remote paths, cleared by them on entry so a
    /// local-file request can never read a stale value.
    ///
    /// The body read is deliberately excluded: streaming decode
    /// interleaves it with CPU work, so it cannot be attributed. What
    /// this measures is the part of a CPU permit's hold time during
    /// which not one byte could be decoded — the quantity that decides
    /// whether bounding requests instead of CPU work is costing
    /// anything (bench/permit-lab).
    static FETCH_SECS: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "server")]
pub(crate) fn clear_fetch_time() {
    FETCH_SECS.set(None);
}

#[cfg(feature = "server")]
pub(crate) fn record_fetch_time(seconds: f64) {
    FETCH_SECS.set(Some(FETCH_SECS.get().unwrap_or(0.0) + seconds));
}

/// Seconds the last remote fetch spent before its first decodable byte,
/// or `None` if this thread's last source was local. Requires the
/// `server` feature, like the remote source paths themselves.
#[cfg(feature = "server")]
pub fn last_fetch_seconds() -> Option<f64> {
    FETCH_SECS.get()
}

/// Bucketed lifetime counts of the decoded-bytes estimate, exposed as
/// a histogram on the server's /metrics page so a cap can be derived
/// from a real corpus instead of guessed. Bounds are powers of two
/// from 1 MiB to 4 GiB.
pub const DECODED_BYTES_BOUNDS: [u64; 13] = [
    1 << 20,
    1 << 21,
    1 << 22,
    1 << 23,
    1 << 24,
    1 << 25,
    1 << 26,
    1 << 27,
    1 << 28,
    1 << 29,
    1 << 30,
    1 << 31,
    1 << 32,
];

static DECODED_BYTES_BUCKETS: [std::sync::atomic::AtomicU64; DECODED_BYTES_BOUNDS.len() + 1] =
    [const { std::sync::atomic::AtomicU64::new(0) }; DECODED_BYTES_BOUNDS.len() + 1];
static DECODED_BYTES_SUM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn record_decoded_bytes(bytes: u64) {
    let slot = DECODED_BYTES_BOUNDS
        .iter()
        .position(|b| bytes <= *b)
        .unwrap_or(DECODED_BYTES_BOUNDS.len());
    DECODED_BYTES_BUCKETS[slot].fetch_add(1, Ordering::Relaxed);
    DECODED_BYTES_SUM.fetch_add(bytes, Ordering::Relaxed);
}

/// `(per-bound counts including the +Inf overflow slot, summed bytes)`.
pub fn decoded_bytes_histogram() -> ([u64; DECODED_BYTES_BOUNDS.len() + 1], u64) {
    let mut counts = [0u64; DECODED_BYTES_BOUNDS.len() + 1];
    for (dst, src) in counts.iter_mut().zip(DECODED_BYTES_BUCKETS.iter()) {
        *dst = src.load(Ordering::Relaxed);
    }
    (counts, DECODED_BYTES_SUM.load(Ordering::Relaxed))
}

pub(crate) fn check_src_pixels(w: usize, h: usize) -> Result<()> {
    let cap = crate::config::config().max_src_pixels;
    let px = (w as u64).saturating_mul(h as u64);
    if px > cap {
        // FileTooLarge, like the byte cap, so both limits classify as
        // ErrorKind::SourceTooLarge (HTTP 413).
        anyhow::bail!(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!("source is {w}x{h} ({px} pixels), over the OXIMG_MAX_SRC_PIXELS limit ({cap})"),
        ));
    }
    Ok(())
}

mod cmyk;
mod encode;
mod error;
mod formats;
mod fuse;
#[cfg(feature = "server")]
mod gcs;
mod gif;
pub use gif::gif_output_counts;
mod jpeg;
mod jpeg_dec;
mod jpeg_rotate;
mod jpegli_enc;
mod resolved;
#[cfg(feature = "server")]
mod s3;
mod strip;
#[cfg(test)]
mod tests;

use cmyk::*;
pub use encode::encode;
use encode::*;
pub use error::{Error, ErrorKind};
use formats::*;
use fuse::*;
// This module, not the `gif` crate — a `mod gif` shadows the extern
// prelude here. gif.rs reaches the crate as `::gif`.
use gif::*;
pub use jpeg::decode_and_resize;
#[cfg_attr(not(test), allow(unused_imports))] // tests.rs reaches these via super::*
use jpeg::*;
use jpegli_enc::{JPEG_APP2, JpegMode, JpegliEncoder};
use resolved::Resolved;
pub use strip::{NotRotated, NotRotatedCode, Removed, StripParams, Stripped, strip};
