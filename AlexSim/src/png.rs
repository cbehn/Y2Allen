//! Pure-Rust PNG decoder for skin atlases (replaces `reborn_media::decode_image`
//! inside the host/Docker simulator without requiring host FFmpeg libraries).

use flate2::read::ZlibDecoder;
use std::{fs, io::Read, path::Path};

const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn decode_image(path: &Path, max_w: u32, max_h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    decode_png_bytes(&bytes, max_w, max_h)
        .map_err(|e| format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()))
}

pub fn decode_png_bytes(bytes: &[u8], max_w: u32, max_h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < 8 || bytes[..8] != SIG {
        return Err("unsupported image format (expected PNG)".into());
    }

    let mut pos = 8;
    let mut ihdr: Option<Ihdr> = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat = Vec::new();

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or("corrupt PNG chunk length")?;
        if data_end + 4 > bytes.len() {
            return Err("truncated PNG chunk".into());
        }
        let data = &bytes[data_start..data_end];
        pos = data_end + 4;

        match kind {
            b"IHDR" => {
                if data.len() != 13 {
                    return Err("invalid PNG IHDR chunk".into());
                }
                let width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                let height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                let bit_depth = data[8];
                let color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                let interlace = data[12];

                if width == 0 || height == 0 {
                    return Err("PNG has zero dimensions".into());
                }
                if width > max_w || height > max_h {
                    return Err(format!(
                        "picture is {width}x{height}, larger than {max_w}x{max_h}"
                    ));
                }
                if compression != 0 || filter != 0 {
                    return Err("unsupported PNG compression/filter method".into());
                }
                if interlace > 1 {
                    return Err("unsupported PNG interlace method".into());
                }
                validate_color_depth(color_type, bit_depth)?;
                ihdr = Some(Ihdr {
                    width,
                    height,
                    bit_depth,
                    color_type,
                    interlace,
                });
            }
            b"PLTE" => {
                if !data.len().is_multiple_of(3) {
                    return Err("invalid PNG palette".into());
                }
                palette = data.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
            }
            b"tRNS" => {
                trns = data.to_vec();
            }
            b"IDAT" => {
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    let hdr = ihdr.ok_or("missing PNG IHDR chunk")?;
    if hdr.color_type == 3 && palette.is_empty() {
        return Err("indexed PNG has no PLTE chunk".into());
    }

    let mut decoder = ZlibDecoder::new(idat.as_slice());
    let mut raw = Vec::new();
    decoder
        .read_to_end(&mut raw)
        .map_err(|e| format!("corrupt PNG image stream: {e}"))?;

    let w = hdr.width as usize;
    let h = hdr.height as usize;
    let mut rgba = vec![0u8; w * h * 4];
    let channels = channels_for(hdr.color_type);
    let bpp = (channels * usize::from(hdr.bit_depth)).div_ceil(8);

    if hdr.interlace == 0 {
        decode_pass(
            &raw,
            &mut 0,
            w,
            h,
            bpp,
            channels,
            &hdr,
            &palette,
            &trns,
            |px, py, pixel| {
                let idx = (py * w + px) * 4;
                rgba[idx..idx + 4].copy_from_slice(&pixel);
            },
        )?;
    } else {
        const START_ROW: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
        const START_COL: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
        const ROW_INC: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];
        const COL_INC: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];

        let mut offset = 0usize;
        for pass in 0..7 {
            if w <= START_COL[pass] || h <= START_ROW[pass] {
                continue;
            }
            let pw = (w - START_COL[pass]).div_ceil(COL_INC[pass]);
            let ph = (h - START_ROW[pass]).div_ceil(ROW_INC[pass]);
            decode_pass(
                &raw,
                &mut offset,
                pw,
                ph,
                bpp,
                channels,
                &hdr,
                &palette,
                &trns,
                |px, py, pixel| {
                    let ox = START_COL[pass] + px * COL_INC[pass];
                    let oy = START_ROW[pass] + py * ROW_INC[pass];
                    let idx = (oy * w + ox) * 4;
                    rgba[idx..idx + 4].copy_from_slice(&pixel);
                },
            )?;
        }
    }

    Ok((hdr.width, hdr.height, rgba))
}

struct Ihdr {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    interlace: u8,
}

fn validate_color_depth(color_type: u8, bit_depth: u8) -> Result<(), String> {
    let ok = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !ok {
        return Err(format!(
            "unsupported PNG color_type={color_type} bit_depth={bit_depth}"
        ));
    }
    Ok(())
}

fn channels_for(color_type: u8) -> usize {
    match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_pass(
    raw: &[u8],
    offset: &mut usize,
    w: usize,
    h: usize,
    bpp: usize,
    channels: usize,
    hdr: &Ihdr,
    palette: &[[u8; 3]],
    trns: &[u8],
    mut emit: impl FnMut(usize, usize, [u8; 4]),
) -> Result<(), String> {
    let row_bytes = (w * channels * usize::from(hdr.bit_depth)).div_ceil(8);
    let mut prev = vec![0u8; row_bytes];
    let mut curr = vec![0u8; row_bytes];

    for y in 0..h {
        if *offset + 1 + row_bytes > raw.len() {
            return Err("truncated PNG scanline".into());
        }
        let filter = raw[*offset];
        *offset += 1;
        let src = &raw[*offset..*offset + row_bytes];
        *offset += row_bytes;

        unfilter(filter, src, &prev, &mut curr, bpp)?;
        for x in 0..w {
            let pixel = read_pixel(&curr, x, channels, hdr, palette, trns)?;
            emit(x, y, pixel);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    Ok(())
}

fn unfilter(
    filter: u8,
    src: &[u8],
    prev: &[u8],
    dst: &mut [u8],
    bpp: usize,
) -> Result<(), String> {
    match filter {
        0 => dst.copy_from_slice(src),
        1 => {
            for i in 0..src.len() {
                let a = if i >= bpp { dst[i - bpp] } else { 0 };
                dst[i] = src[i].wrapping_add(a);
            }
        }
        2 => {
            for i in 0..src.len() {
                dst[i] = src[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..src.len() {
                let a = if i >= bpp { dst[i - bpp] } else { 0 };
                let b = prev[i];
                let avg = ((u16::from(a) + u16::from(b)) / 2) as u8;
                dst[i] = src[i].wrapping_add(avg);
            }
        }
        4 => {
            for i in 0..src.len() {
                let a = if i >= bpp { dst[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                dst[i] = src[i].wrapping_add(paeth(a, b, c));
            }
        }
        _ => return Err(format!("invalid PNG scanline filter {filter}")),
    }
    Ok(())
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a);
    let b = i32::from(b);
    let c = i32::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn read_pixel(
    row: &[u8],
    x: usize,
    channels: usize,
    hdr: &Ihdr,
    palette: &[[u8; 3]],
    trns: &[u8],
) -> Result<[u8; 4], String> {
    let depth = hdr.bit_depth;
    let sample_raw = |ch: usize| -> u16 {
        let idx = x * channels + ch;
        match depth {
            1 | 2 | 4 => {
                let per_byte = 8 / usize::from(depth);
                let byte = row[idx / per_byte];
                let shift = 8 - usize::from(depth) * (1 + (idx % per_byte));
                let mask = (1u8 << depth) - 1;
                u16::from((byte >> shift) & mask)
            }
            8 => u16::from(row[idx]),
            16 => u16::from_be_bytes([row[idx * 2], row[idx * 2 + 1]]),
            _ => 0,
        }
    };
    let to_u8 = |v: u16| -> u8 {
        match depth {
            1 => if v != 0 { 255 } else { 0 },
            2 => (v * 85) as u8,
            4 => (v * 17) as u8,
            8 => v as u8,
            16 => (v >> 8) as u8,
            _ => 0,
        }
    };

    Ok(match hdr.color_type {
        0 => {
            let raw = sample_raw(0);
            let g = to_u8(raw);
            let a = if trns.len() >= 2 && raw == u16::from_be_bytes([trns[0], trns[1]]) {
                0
            } else {
                255
            };
            [g, g, g, a]
        }
        2 => {
            let (r_raw, g_raw, b_raw) = (sample_raw(0), sample_raw(1), sample_raw(2));
            let a = if trns.len() >= 6
                && r_raw == u16::from_be_bytes([trns[0], trns[1]])
                && g_raw == u16::from_be_bytes([trns[2], trns[3]])
                && b_raw == u16::from_be_bytes([trns[4], trns[5]])
            {
                0
            } else {
                255
            };
            [to_u8(r_raw), to_u8(g_raw), to_u8(b_raw), a]
        }
        3 => {
            let idx = usize::from(sample_raw(0));
            let rgb = palette
                .get(idx)
                .copied()
                .ok_or("PNG palette index out of range")?;
            let a = trns.get(idx).copied().unwrap_or(255);
            [rgb[0], rgb[1], rgb[2], a]
        }
        4 => {
            let g = to_u8(sample_raw(0));
            let a = to_u8(sample_raw(1));
            [g, g, g, a]
        }
        6 => [
            to_u8(sample_raw(0)),
            to_u8(sample_raw(1)),
            to_u8(sample_raw(2)),
            to_u8(sample_raw(3)),
        ],
        _ => unreachable!(),
    })
}
