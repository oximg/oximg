//! Links and calls jpegli's own API extensions, and checks that each
//! one reaches the encoder or decoder: every test compares an encode
//! with the knob against one without it.

use jpegli_sys::*;
use std::os::raw::{c_uchar, c_ulong};
use std::{mem, ptr, slice};

const W: usize = 96;
const H: usize = 64;

/// A smooth gradient with some texture, RGB8.
fn rgb() -> Vec<u8> {
    let mut seed = 0x9E37_79B9u32;
    (0..W * H * 3)
        .map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (x, c) = ((i / 3) % W, i % 3);
            ((x * 255 / W) as u8).wrapping_add((c as u8) * 40) ^ (seed >> 28) as u8
        })
        .collect()
}

/// Encodes `rgb()` at quality 85: `before` runs before
/// jpegli_set_defaults (the setters encode.h orders there), `configure`
/// after jpegli_set_quality; `rows` overrides the scanline bytes (for
/// jpegli_set_input_format).
fn encode_with(
    before: impl FnOnce(&mut jpegli_compress_struct),
    configure: impl FnOnce(&mut jpegli_compress_struct),
    rows: Option<(Vec<u8>, usize)>,
) -> Vec<u8> {
    let px = rgb();
    let (data, stride) = rows.unwrap_or((px, W * 3));
    // SAFETY: the libjpeg calling sequence on zeroed structs; the error
    // manager and output buffer outlive the encode, and every scanline
    // pointer is `stride` bytes into `data`.
    unsafe {
        let mut err: jpegli_error_mgr = mem::zeroed();
        let mut cinfo: jpegli_compress_struct = mem::zeroed();
        cinfo.common.err = jpegli_std_error(&mut err);
        jpegli_create_compress(&mut cinfo);
        let mut buf: *mut c_uchar = ptr::null_mut();
        let mut len: c_ulong = 0;
        jpegli_mem_dest(&mut cinfo, &mut buf, &mut len);
        cinfo.image_width = W as JDIMENSION;
        cinfo.image_height = H as JDIMENSION;
        cinfo.input_components = 3;
        cinfo.in_color_space = J_COLOR_SPACE::JCS_RGB;
        before(&mut cinfo);
        jpegli_set_defaults(&mut cinfo);
        jpegli_set_quality(&mut cinfo, 85, 0);
        configure(&mut cinfo);
        jpegli_start_compress(&mut cinfo, 1);
        let rows: Vec<JSAMPROW> = (0..H).map(|y| data.as_ptr().add(y * stride)).collect();
        jpegli_write_scanlines(&mut cinfo, rows.as_ptr(), H as JDIMENSION);
        jpegli_finish_compress(&mut cinfo);
        let out = slice::from_raw_parts(buf, len as usize).to_vec();
        jpegli_destroy_compress(&mut cinfo);
        libc::free(buf.cast());
        out
    }
}

fn encode(configure: impl FnOnce(&mut jpegli_compress_struct)) -> Vec<u8> {
    encode_with(|_| {}, configure, None)
}

fn encode_before(before: impl FnOnce(&mut jpegli_compress_struct)) -> Vec<u8> {
    encode_with(before, |_| {}, None)
}

/// Marker segments before the first SOS, then the SOS count.
fn markers(jpeg: &[u8]) -> (Vec<(u8, Vec<u8>)>, usize) {
    let (mut out, mut scans, mut i) = (Vec::new(), 0, 2);
    while i + 3 < jpeg.len() {
        if jpeg[i] != 0xFF || jpeg[i + 1] == 0 || (0xD0..=0xD7).contains(&jpeg[i + 1]) {
            i += 1;
            continue;
        }
        let m = jpeg[i + 1];
        if m == 0xD9 {
            break;
        }
        let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        if m == 0xDA {
            scans += 1;
        } else if scans == 0 {
            out.push((m, jpeg[i + 4..i + 2 + len].to_vec()));
        }
        i += 2 + len;
    }
    (out, scans)
}

fn sof(jpeg: &[u8]) -> Vec<u8> {
    let (segs, _) = markers(jpeg);
    segs.into_iter()
        .find(|(m, _)| matches!(m, 0xC0..=0xC2))
        .expect("no SOF")
        .1
}

#[test]
fn quality_maps_to_a_falling_distance() {
    // SAFETY: pure functions.
    let (d50, d90) = unsafe {
        (
            jpegli_quality_to_distance(50),
            jpegli_quality_to_distance(90),
        )
    };
    assert!(d90 > 0.0 && d90 < d50, "q90 {d90}, q50 {d50}");
}

#[test]
fn bytes_per_sample() {
    // SAFETY: pure function.
    let b = |t| unsafe { jpegli_bytes_per_sample(t) };
    assert_eq!(b(JpegliDataType::JPEGLI_TYPE_UINT8), 1);
    assert_eq!(b(JpegliDataType::JPEGLI_TYPE_UINT16), 2);
    assert_eq!(b(JpegliDataType::JPEGLI_TYPE_FLOAT), 4);
}

#[test]
fn distance_sets_the_tables() {
    // SAFETY (all closures): called in the kEncStart state.
    let fine = encode(|c| unsafe { jpegli_set_distance(c, 0.5, 0) });
    let coarse = encode(|c| unsafe { jpegli_set_distance(c, 4.0, 0) });
    assert!(
        fine.len() > coarse.len(),
        "{} <= {}",
        fine.len(),
        coarse.len()
    );
    // A table per chroma component.
    let tables: usize = markers(&coarse)
        .0
        .iter()
        .filter(|(m, _)| *m == 0xDB)
        .map(|(_, p)| {
            let (mut i, mut n) = (0, 0);
            while i < p.len() {
                i += 1 + if p[i] >> 4 == 0 { 64 } else { 128 };
                n += 1;
            }
            n
        })
        .sum();
    assert_eq!(tables, 3);
}

#[test]
fn psnr_target_sets_the_size() {
    // SAFETY: kEncStart.
    let psnr = |db| encode(|c| unsafe { jpegli_set_psnr(c, db, 0.2, 0.1, 25.0) });
    let (low, high) = (psnr(24.0), psnr(40.0));
    assert!(low.len() < high.len(), "{} >= {}", low.len(), high.len());
}

#[test]
fn adaptive_quantization_toggles() {
    let on = encode(|_| {});
    let off = encode(|c| unsafe { jpegli_enable_adaptive_quantization(c, 0) });
    assert_ne!(on, off);
}

#[test]
fn standard_tables_differ_from_jpeglis() {
    let own = encode(|_| {});
    let std = encode_before(|c| unsafe { jpegli_use_standard_quant_tables(c) });
    let dqt = |j: &[u8]| {
        markers(j)
            .0
            .into_iter()
            .find(|(m, _)| *m == 0xDB)
            .unwrap()
            .1
    };
    assert_ne!(dqt(&own), dqt(&std));
}

/// Without a caller scan script, the level picks jpegli's: 0 is one
/// full-spectrum scan, which jpegli writes as sequential (it derives
/// progressive_mode from the script).
#[test]
fn progressive_level_sets_the_scan_script() {
    let scans = |level| {
        // SAFETY: kEncStart.
        let jpeg = encode(|c| unsafe { jpegli_set_progressive_level(c, level) });
        let progressive = markers(&jpeg).0.iter().any(|(m, _)| *m == 0xC2);
        (progressive, markers(&jpeg).1)
    };
    let (l0, l1, l2) = (scans(0), scans(1), scans(2));
    assert_eq!(l0, (false, 1));
    assert!(l1.0 && l2.0, "{l1:?} {l2:?}");
    assert!(l1.1 < l2.1, "{l1:?} {l2:?}");
}

#[test]
fn xyb_mode_stores_rgb_with_blue_subsampled() {
    let jpeg = encode_before(|c| unsafe { jpegli_set_xyb_mode(c) });
    let f = sof(&jpeg);
    let comps: Vec<(u8, u8)> = (0..usize::from(f[5]))
        .map(|k| (f[6 + 3 * k], f[7 + 3 * k]))
        .collect();
    assert_eq!(comps, [(b'R', 0x22), (b'G', 0x22), (b'B', 0x11)]);
}

#[test]
fn cicp_transfer_function_is_accepted() {
    // 13 is sRGB; the 8-bit input path must still encode.
    let jpeg = encode_before(|c| unsafe { jpegli_set_cicp_transfer_function(c, 13) });
    assert_eq!(&jpeg[..2], [0xFF, 0xD8]);
}

#[test]
fn calc_jpeg_dimensions_links_and_fills_them() {
    encode(|c| {
        // SAFETY: kEncStart, dimensions set.
        unsafe { jpegli_calc_jpeg_dimensions(c) };
        assert_eq!(
            (c.jpegli_width, c.jpegli_height),
            (W as JDIMENSION, H as JDIMENSION)
        );
    });
}

#[test]
fn float_input_encodes_the_same_frame() {
    let px = rgb();
    let floats: Vec<u8> = px
        .iter()
        .flat_map(|&v| (f32::from(v) / 255.0).to_ne_bytes())
        .collect();
    let u8_path = encode(|_| {});
    let f32_path = encode_with(
        |_| {},
        |c| unsafe {
            jpegli_set_input_format(
                c,
                JpegliDataType::JPEGLI_TYPE_FLOAT,
                JpegliEndianness::JPEGLI_NATIVE_ENDIAN,
            )
        },
        Some((floats, W * 3 * 4)),
    );
    assert_eq!(sof(&u8_path), sof(&f32_path));
    let ratio = f32_path.len() as f64 / u8_path.len() as f64;
    assert!((0.9..1.1).contains(&ratio), "{ratio}");
}

#[test]
fn float_output_matches_u8_output() {
    let jpeg = encode(|_| {});
    let decode = |float: bool| -> Vec<f32> {
        // SAFETY: the libjpeg decode sequence on zeroed structs; each
        // row pointer has room for one output row of the chosen type.
        unsafe {
            let mut err: jpegli_error_mgr = mem::zeroed();
            let mut d: jpegli_decompress_struct = mem::zeroed();
            d.common.err = jpegli_std_error(&mut err);
            jpegli_create_decompress(&mut d);
            jpegli_mem_src(&mut d, jpeg.as_ptr(), jpeg.len() as c_ulong);
            jpegli_read_header(&mut d, 1);
            if float {
                jpegli_set_output_format(
                    &mut d,
                    JpegliDataType::JPEGLI_TYPE_FLOAT,
                    JpegliEndianness::JPEGLI_NATIVE_ENDIAN,
                );
            }
            jpegli_start_decompress(&mut d);
            let row = d.output_width as usize * d.output_components as usize;
            let size = if float { 4 } else { 1 };
            let mut buf = vec![0u8; row * size * d.output_height as usize];
            while (d.output_scanline as usize) < d.output_height as usize {
                let mut p = buf
                    .as_mut_ptr()
                    .add(d.output_scanline as usize * row * size);
                jpegli_read_scanlines(&mut d, &mut p, 1);
            }
            jpegli_finish_decompress(&mut d);
            jpegli_destroy_decompress(&mut d);
            if float {
                buf.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_ne_bytes(*b) * 255.0)
                    .collect()
            } else {
                buf.iter().map(|&v| f32::from(v)).collect()
            }
        }
    };
    let (a, b) = (decode(false), decode(true));
    assert_eq!(a.len(), b.len());
    let worst = a
        .iter()
        .zip(&b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max);
    assert!(worst <= 1.0, "max |u8 - f32*255| = {worst}");
}

/// A setter's fatal error reaches a panicking error_exit and unwinds out
/// through the binding to catch_unwind, as oximg's encoder relies on
/// (FLOAT16 is rejected at c7d342c). This needs the C-unwind
/// declaration; it cannot detect a plain "C" one, as unwinding through
/// that is undefined behaviour, which this build happens to survive.
#[test]
fn setter_errors_unwind() {
    extern "C-unwind" fn panic_exit(_: &mut jpegli_common_struct) {
        std::panic::resume_unwind(Box::new("jpegli error"));
    }
    let caught = std::panic::catch_unwind(|| {
        encode(|c| unsafe {
            (*c.common.err).error_exit = Some(panic_exit);
            jpegli_set_input_format(
                c,
                JpegliDataType::JPEGLI_TYPE_FLOAT16,
                JpegliEndianness::JPEGLI_NATIVE_ENDIAN,
            );
        })
    });
    assert!(caught.is_err(), "FLOAT16 input was accepted");
}
