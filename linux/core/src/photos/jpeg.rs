//! Optional conversion of HEIC photos before the upload.

use crate::error::{Error, Result};
use jpeg_encoder::{ColorType, Encoder};
use libheif_rs::{ColorPrimaries, ColorSpace, DecodingOptions, HeifContext, ImageHandle, LibHeif, RgbChroma, TransferCharacteristics};
use std::path::Path;

/// The JPEG name for a HEIC photo, or none for any other file.
pub fn name(filename: &str) -> Option<String> {
    let ext = filename.rsplit_once('.')?.1.to_ascii_lowercase();
    if !matches!(ext.as_str(), "heic" | "heif") { return None; }
    Some(format!("{}.jpg", &filename[..filename.len() - ext.len() - 1]))
}

/// Keeps size, colour profile and capture metadata. The pixels are stored
/// upright. Leaves out the HDR gain map, which only Apple's encoder can carry over.
pub fn convert(source: &Path, target: &Path, name: &str) -> Result<()> {
    let failed = |reason: String| Error::Drive(format!("{name} could not be converted to JPEG: {reason}"));
    let data = std::fs::read(source)?;
    let context = HeifContext::read_from_bytes(&data).map_err(|error| failed(error.to_string()))?;
    let handle = context.primary_image_handle().map_err(|error| failed(error.to_string()))?;
    let profile = handle.color_profile_raw().map(|profile| profile.data).filter(|data| !data.is_empty());
    if profile.is_none() && !is_srgb(&handle) { return Err(failed("its colours need a profile that the file does not have.".into())); }

    let mut options = DecodingOptions::new().ok_or_else(|| failed("out of memory".into()))?;
    options.set_convert_hdr_to_8bit(true);
    options.set_strict_decoding(true);
    let image = LibHeif::new().decode(&handle, ColorSpace::Rgb(RgbChroma::Rgb), Some(options))
        .map_err(|error| failed(error.to_string()))?;
    let planes = image.planes();
    let plane = planes.interleaved.ok_or_else(|| failed("it has no pixels.".into()))?;
    let (width, height) = (plane.width, plane.height);
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else { return Err(failed("it is too large for a JPEG.".into())) };
    let row = width as usize * 3;
    if plane.bits_per_pixel != 8 || w == 0 || h == 0 { return Err(failed("its pixel format is not supported.".into())); }
    let mut pixels = Vec::with_capacity(row * height as usize);
    for line in plane.data.chunks(plane.stride).take(height as usize) { pixels.extend_from_slice(&line[..row]); }

    let mut output = Vec::new();
    let mut encoder = Encoder::new(&mut output, 90);
    for block in handle.all_metadata() {
        if block.item_type.0 == *b"Exif" {
            // Starts with the offset of the TIFF header behind this number.
            let Some((offset, rest)) = block.raw_data.split_first_chunk::<4>() else { continue };
            let Some(tiff) = rest.get(u32::from_be_bytes(*offset) as usize..) else { continue };
            let mut tiff = tiff.to_vec();
            make_upright(&mut tiff, width, height);
            encoder.add_exif_metadata(&tiff).map_err(|error| failed(error.to_string()))?;
        } else if block.content_type == "application/rdf+xml" {
            let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
            xmp.extend(upright_xmp(&block.raw_data));
            encoder.add_app_segment(1, xmp).map_err(|error| failed(error.to_string()))?;
        }
    }
    if let Some(profile) = &profile { encoder.add_icc_profile(profile).map_err(|error| failed(error.to_string()))?; }
    encoder.encode(&pixels, w, h, ColorType::Rgb).map_err(|error| failed(error.to_string()))?;
    std::fs::write(target, output)?;
    Ok(())
}

fn is_srgb(handle: &ImageHandle) -> bool {
    let Some(profile) = handle.color_profile_nclx() else { return true };
    let primaries = matches!(profile.color_primaries(), ColorPrimaries::ITU_R_BT_709_5 | ColorPrimaries::Unspecified);
    primaries && matches!(profile.transfer_characteristics(), TransferCharacteristics::ITU_R_BT_709_5
        | TransferCharacteristics::ITU_R_BT_601_6 | TransferCharacteristics::IEC_61966_2_1 | TransferCharacteristics::Unspecified)
}

/// The decoder already turned the pixels, so nobody may turn them again.
fn make_upright(tiff: &mut [u8], width: u32, height: u32) {
    let little = tiff.starts_with(b"II");
    let short = |tiff: &[u8], at: usize| -> Option<u16> {
        let bytes = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    };
    let long = |tiff: &[u8], at: usize| -> Option<u32> {
        let bytes = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
    };
    let set = |tiff: &mut [u8], entry: usize, value: u32| {
        let bytes: Vec<u8> = match short(tiff, entry + 2) {
            Some(3) => { let value = value as u16; (if little { value.to_le_bytes() } else { value.to_be_bytes() }).to_vec() }
            Some(4) => (if little { value.to_le_bytes() } else { value.to_be_bytes() }).to_vec(),
            _ => return,
        };
        if let Some(place) = tiff.get_mut(entry + 8..entry + 8 + bytes.len()) { place.copy_from_slice(&bytes); }
    };
    let mut directories = vec![long(tiff, 4)];
    // Only the main image and its details, not the preview.
    for depth in 0..2 {
        let Some(start) = directories.get(depth).copied().flatten().map(|start| start as usize) else { continue };
        let Some(count) = short(tiff, start) else { continue };
        for entry in (0..count as usize).map(|position| start + 2 + position * 12) {
            match short(tiff, entry) {
                Some(0x0112) => set(tiff, entry, 1),
                Some(0xa002) => set(tiff, entry, width),
                Some(0xa003) => set(tiff, entry, height),
                Some(0x8769) if depth == 0 => directories.push(long(tiff, entry + 8)),
                _ => {}
            }
        }
    }
}

fn upright_xmp(data: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    for tag in [&b"tiff:Orientation=\""[..], b"tiff:Orientation>"] {
        if let Some(at) = data.windows(tag.len()).position(|part| part == tag)
            && let Some(value) = data.get_mut(at + tag.len()) && value.is_ascii_digit() { *value = b'1'; }
    }
    data
}
