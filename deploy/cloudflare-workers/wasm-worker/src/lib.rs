//! Path B: oximg's pipeline as a plain wasm32-wasip1 reactor with a C
//! ABI. src/index.js (a JS Worker) owns HTTP and the WASI shim; this
//! module only turns bytes into bytes.
//!
//! JS: p = oximg_alloc(n); copy the source in; r = oximg_process(p, n,
//! w, h, fmt, q); read the Out at r; oximg_out_free(r).
//!
//! `oximg_decode` and `oximg_encode` take the same path for raw pixels
//! (RGB8 or RGBA8): JPEG to pixels and pixels to JPEG, the jpeg-js
//! shape. `oximg_probe` reads a header's format and size, so a caller
//! can refuse a source before paying for its decode.

use oximg::pipeline::{self, Encoder, ImageFormat, Params};

/// Read by JS at fixed offsets: seven little-endian u32 words.
#[repr(C)]
pub struct Out {
    /// 0 = ok, 1 = pipeline error (the message is in ptr/len).
    status: u32,
    /// Output format code (same table as `fmt`), or 0 on error.
    format: u32,
    /// Image bytes on success, a UTF-8 error message on failure.
    ptr: *mut u8,
    len: usize,
    cap: usize,
    /// Pixel dimensions for `oximg_decode`; 0 elsewhere.
    width: u32,
    height: u32,
}

fn out(status: u32, format: u32, mut bytes: Vec<u8>, width: u32, height: u32) -> *mut Out {
    let out = Box::new(Out {
        status,
        format,
        ptr: bytes.as_mut_ptr(),
        len: bytes.len(),
        cap: bytes.capacity(),
        width,
        height,
    });
    std::mem::forget(bytes);
    Box::into_raw(out)
}

fn fail(msg: String) -> *mut Out {
    out(1, 0, msg.into_bytes(), 0, 0)
}

fn err(e: pipeline::Error) -> *mut Out {
    fail(format!("{:?}: {e}", e.kind()))
}

fn format_from_code(c: u32) -> Option<ImageFormat> {
    match c {
        1 => Some(ImageFormat::Jpeg),
        2 => Some(ImageFormat::Png),
        3 => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn code_from_format(f: ImageFormat) -> u32 {
    match f {
        ImageFormat::Jpeg => 1,
        ImageFormat::Png => 2,
        ImageFormat::Webp => 3,
        // Probe-only: there is no AVIF in this build, and GIF has no
        // encoder, so oximg_process never outputs either.
        ImageFormat::Avif => 4,
        ImageFormat::Gif => 5,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn oximg_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `p`/`cap` must come from `oximg_alloc(cap)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_free(p: *mut u8, cap: usize) {
    drop(unsafe { Vec::from_raw_parts(p, 0, cap) });
}

/// # Safety
/// `src` must point to `len` initialized bytes owned by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_process(
    src: *const u8,
    len: usize,
    max_w: u32,
    max_h: u32,
    fmt: u32,
    quality: f32,
) -> *mut Out {
    let src = unsafe { std::slice::from_raw_parts(src, len) };
    let p = Params {
        max_width: if max_w == 0 { u32::MAX } else { max_w },
        max_height: if max_h == 0 { u32::MAX } else { max_h },
        quality: if quality > 0.0 { quality } else { 80.0 },
        output: format_from_code(fmt),
        ..Params::default()
    };
    match pipeline::process(src, &p) {
        Ok((bytes, f)) => out(0, code_from_format(f), bytes, 0, 0),
        Err(e) => err(e),
    }
}

/// A source's format and stored dimensions, from its header alone.
/// `format` uses the code table above; `bytes` is empty.
///
/// # Safety
/// `src` must point to `len` initialized bytes owned by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_probe(src: *const u8, len: usize) -> *mut Out {
    let src = unsafe { std::slice::from_raw_parts(src, len) };
    match pipeline::probe(src) {
        Ok((f, w, h)) => out(0, code_from_format(f), Vec::new(), w as u32, h as u32),
        Err(e) => err(e),
    }
}

/// JPEG to packed pixels at full size: RGB8 for `channels` 3, RGBA8
/// (alpha 255) for 4. EXIF orientation is applied, as on the server, so
/// width/height are the displayed dimensions.
///
/// # Safety
/// `src` must point to `len` initialized bytes owned by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_decode(src: *const u8, len: usize, channels: u32) -> *mut Out {
    let src = unsafe { std::slice::from_raw_parts(src, len) };
    if channels != 3 && channels != 4 {
        return fail(format!("channels is {channels}, want 3 or 4"));
    }
    match pipeline::decode_and_resize(src, u32::MAX, u32::MAX, 1) {
        Ok((rgb, w, h)) if channels == 3 => out(0, 0, rgb, w as u32, h as u32),
        Ok((rgb, w, h)) => {
            // Here, not in JS: a JS byte loop over a 12 MP frame costs
            // tens of ms, and the RGB frame is freed before returning.
            let mut rgba = Vec::with_capacity(w * h * 4);
            for px in rgb.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out(0, 0, rgba, w as u32, h as u32)
        }
        Err(e) => err(e),
    }
}

const JPEG_MAX_DIMENSION: u32 = 65500;

/// Packed RGB8 (`channels` 3) or RGBA8 (4) to JPEG. Alpha is dropped,
/// as jpeg-js does. `encoder`: 0 jpegli (the default), 1 mozjpeg fast,
/// 2 mozjpeg small; see `pipeline::Encoder`.
///
/// # Safety
/// `px` must point to `len` initialized bytes owned by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_encode(
    px: *const u8,
    len: usize,
    w: u32,
    h: u32,
    channels: u32,
    quality: f32,
    encoder: u32,
) -> *mut Out {
    let px = unsafe { std::slice::from_raw_parts(px, len) };
    if channels != 3 && channels != 4 {
        return fail(format!("channels is {channels}, want 3 or 4"));
    }
    // encode() indexes rows by w*h*3; a short buffer must be an error,
    // not an out-of-bounds trap.
    let want = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(channels as usize));
    if w == 0 || h == 0 || want != Some(len) {
        return fail(format!("pixels are {len} bytes, want {w}x{h}x{channels}"));
    }
    // libjpeg's JPEG_MAX_DIMENSION, which jpegli and mozjpeg both
    // enforce through error_exit: that unwinds, and under panic=abort
    // it traps the instance instead of returning an error.
    if w > JPEG_MAX_DIMENSION || h > JPEG_MAX_DIMENSION {
        return fail(format!(
            "{w}x{h} exceeds JPEG's {JPEG_MAX_DIMENSION} px per axis"
        ));
    }
    let rgb: std::borrow::Cow<[u8]> = if channels == 3 {
        px.into()
    } else {
        let mut rgb = Vec::with_capacity(len / 4 * 3);
        for p in px.chunks_exact(4) {
            rgb.extend_from_slice(&p[..3]);
        }
        rgb.into()
    };
    let p = Params {
        quality: if quality > 0.0 { quality } else { 80.0 },
        encoder: match encoder {
            1 => Encoder::MozFast,
            2 => Encoder::MozSmall,
            _ => Encoder::Jpegli,
        },
        output: Some(ImageFormat::Jpeg),
        ..Params::default()
    };
    match pipeline::encode(&rgb, w as usize, h as usize, &p) {
        Ok(bytes) => out(0, 1, bytes, 0, 0),
        Err(e) => err(e),
    }
}

/// # Safety
/// `out` must come from `oximg_process` and not be freed twice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oximg_out_free(out: *mut Out) {
    let out = unsafe { Box::from_raw(out) };
    drop(unsafe { Vec::from_raw_parts(out.ptr, out.len, out.cap) });
}
