use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, Rgba, RgbaImage};
use smallvec::smallvec;

const QR_QUIET_ZONE_MODULES: usize = 4;
const QR_PAD_EVEN: u8 = 0xec;
const QR_PAD_ODD: u8 = 0x11;
const QR_FORMAT_MASK: u16 = 0x5412;
const QR_FORMAT_POLY: u16 = 0x537;
const GF256_POLY: u16 = 0x11d;
const BYTE_MODE_INDICATOR: u8 = 0b0100;

struct VersionSpec {
    size: usize,
    data_codewords: usize,
    num_blocks: usize,
    ec_per_block: usize,
    align_pos: Option<usize>,
}

/// ISO/IEC 18004 Error Correction Level M parameters for Versions 1..=6 (up to 106 bytes).
const VERSION_SPECS_M: [VersionSpec; 6] = [
    VersionSpec {
        size: 21,
        data_codewords: 16,
        num_blocks: 1,
        ec_per_block: 10,
        align_pos: None,
    },
    VersionSpec {
        size: 25,
        data_codewords: 28,
        num_blocks: 1,
        ec_per_block: 16,
        align_pos: Some(18),
    },
    VersionSpec {
        size: 29,
        data_codewords: 44,
        num_blocks: 1,
        ec_per_block: 26,
        align_pos: Some(22),
    },
    VersionSpec {
        size: 33,
        data_codewords: 64,
        num_blocks: 2,
        ec_per_block: 18,
        align_pos: Some(26),
    },
    VersionSpec {
        size: 37,
        data_codewords: 86,
        num_blocks: 2,
        ec_per_block: 24,
        align_pos: Some(30),
    },
    VersionSpec {
        size: 41,
        data_codewords: 108,
        num_blocks: 4,
        ec_per_block: 16,
        align_pos: Some(34),
    },
];

/// Encoded ISO/IEC 18004 QR Code matrix (EC Level M).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Encodes arbitrary UTF-8 bytes into an ISO/IEC 18004 Version 1..=6 (EC Level M) QR matrix.
    pub fn encode(data: &[u8]) -> Option<Self> {
        let spec = select_version_spec(data.len())?;
        let data_codewords = build_byte_mode_codewords(data, spec.data_codewords)?;
        let full_stream = interleave_blocks_with_ecc(&data_codewords, spec);

        let mut modules = vec![false; spec.size * spec.size];
        let mut is_function = vec![false; spec.size * spec.size];

        draw_function_patterns(spec, &mut modules, &mut is_function);
        place_data_bits(spec.size, &full_stream, &mut modules, &is_function);

        let best_mask = (0_u8..8)
            .min_by_key(|&mask| {
                let mut candidate = modules.clone();
                apply_mask(spec.size, mask, &mut candidate, &is_function);
                draw_format_bits(spec.size, mask, &mut candidate);
                penalty_score(spec.size, &candidate)
            })
            .unwrap_or(0);

        apply_mask(spec.size, best_mask, &mut modules, &is_function);
        draw_format_bits(spec.size, best_mask, &mut modules);

        Some(Self {
            size: spec.size,
            modules,
        })
    }

    pub fn is_dark(&self, row: usize, col: usize) -> bool {
        self.modules
            .get(row * self.size + col)
            .copied()
            .unwrap_or(false)
    }

    /// Renders this QR matrix into a crisp BGRA/RGBA `RgbaImage` with a 4-module white quiet zone.
    pub fn to_rgba_image(&self, module_px: u32) -> RgbaImage {
        let scale = module_px.max(1) as usize;
        let total_modules = self.size + QR_QUIET_ZONE_MODULES * 2;
        let img_px = (total_modules * scale) as u32;
        let light = Rgba([255, 255, 255, 255]);
        let dark = Rgba([18, 18, 18, 255]);
        let mut img = RgbaImage::from_pixel(img_px, img_px, light);

        for row in 0..self.size {
            for col in 0..self.size {
                if !self.is_dark(row, col) {
                    continue;
                }
                let x0 = ((col + QR_QUIET_ZONE_MODULES) * scale) as u32;
                let y0 = ((row + QR_QUIET_ZONE_MODULES) * scale) as u32;
                for dy in 0..scale as u32 {
                    for dx in 0..scale as u32 {
                        img.put_pixel(x0 + dx, y0 + dy, dark);
                    }
                }
            }
        }
        img
    }
}

/// Encodes `text` as a QR code and wraps it in a GPUI [`RenderImage`] ready for `gpui::img(...)`.
pub fn encode_qr_render_image(text: &str, module_px: u32) -> Option<Arc<RenderImage>> {
    let matrix = QrMatrix::encode(text.as_bytes())?;
    let rgba = matrix.to_rgba_image(module_px);
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(rgba)])))
}

fn select_version_spec(byte_len: usize) -> Option<&'static VersionSpec> {
    // Byte mode header is 4-bit mode + 8-bit length + 4-bit terminator = 2 bytes overhead.
    VERSION_SPECS_M
        .iter()
        .find(|spec| byte_len + 2 <= spec.data_codewords)
}

fn build_byte_mode_codewords(data: &[u8], capacity: usize) -> Option<Vec<u8>> {
    if data.len() > 255 || data.len() + 2 > capacity {
        return None;
    }

    let mut bits = Vec::with_capacity(capacity * 8);
    push_bits(&mut bits, u32::from(BYTE_MODE_INDICATOR), 4);
    push_bits(&mut bits, data.len() as u32, 8);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }

    let max_bits = capacity * 8;
    let terminator_len = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator_len);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut codewords = Vec::with_capacity(capacity);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0_u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        codewords.push(byte);
    }

    let mut pad_toggle = false;
    while codewords.len() < capacity {
        codewords.push(if pad_toggle { QR_PAD_ODD } else { QR_PAD_EVEN });
        pad_toggle = !pad_toggle;
    }
    Some(codewords)
}

fn push_bits(out: &mut Vec<bool>, value: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((value >> i) & 1) != 0);
    }
}

fn interleave_blocks_with_ecc(data_codewords: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let data_per_block = spec.data_codewords / spec.num_blocks;
    let gen_poly = rs_generator_poly(spec.ec_per_block);

    let mut data_blocks = Vec::with_capacity(spec.num_blocks);
    let mut ec_blocks = Vec::with_capacity(spec.num_blocks);

    for block_idx in 0..spec.num_blocks {
        let start = block_idx * data_per_block;
        let slice = &data_codewords[start..start + data_per_block];
        let ecc = rs_compute_remainder(slice, &gen_poly);
        data_blocks.push(slice);
        ec_blocks.push(ecc);
    }

    let mut out = Vec::with_capacity(spec.data_codewords + spec.num_blocks * spec.ec_per_block);
    for i in 0..data_per_block {
        for block in &data_blocks {
            out.push(block[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for ecc in &ec_blocks {
            out.push(ecc[i]);
        }
    }
    out
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0_u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let carry = (a & 0x80) != 0;
        a <<= 1;
        if carry {
            a ^= (GF256_POLY & 0xff) as u8;
        }
        b >>= 1;
    }
    res
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    let mut poly = vec![0_u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1_u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_compute_remainder(data: &[u8], gen_poly: &[u8]) -> Vec<u8> {
    let degree = gen_poly.len();
    let mut rem = vec![0_u8; degree];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[degree - 1] = 0;
        for (slot, &coeff) in rem.iter_mut().zip(gen_poly) {
            *slot ^= gf_mul(coeff, factor);
        }
    }
    rem
}

fn set_fn_module(
    size: usize,
    row: usize,
    col: usize,
    dark: bool,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    let idx = row * size + col;
    modules[idx] = dark;
    is_function[idx] = true;
}

fn draw_function_patterns(spec: &VersionSpec, modules: &mut [bool], is_function: &mut [bool]) {
    let size = spec.size;
    // Timing patterns
    for i in 0..size {
        set_fn_module(size, 6, i, i % 2 == 0, modules, is_function);
        set_fn_module(size, i, 6, i % 2 == 0, modules, is_function);
    }
    // Finder patterns + separators
    draw_finder(size, 3, 3, modules, is_function);
    draw_finder(size, 3, size - 4, modules, is_function);
    draw_finder(size, size - 4, 3, modules, is_function);

    // Alignment pattern (Versions 2..=6 have a single center at (align_pos, align_pos))
    if let Some(pos) = spec.align_pos {
        draw_alignment(size, pos, pos, modules, is_function);
    }

    // Reserve format information areas + fixed dark module
    reserve_format_areas(size, modules, is_function);
}

fn draw_finder(
    size: usize,
    center_r: usize,
    center_c: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    for dr in -4_isize..=4 {
        for dc in -4_isize..=4 {
            let r = center_r as isize + dr;
            let c = center_c as isize + dc;
            if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                continue;
            }
            let dist = dr.abs().max(dc.abs());
            let dark = dist != 2 && dist != 4;
            set_fn_module(size, r as usize, c as usize, dark, modules, is_function);
        }
    }
}

fn draw_alignment(
    size: usize,
    center_r: usize,
    center_c: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    for dr in -2_isize..=2 {
        for dc in -2_isize..=2 {
            let dist = dr.abs().max(dc.abs());
            let dark = dist != 1;
            set_fn_module(
                size,
                (center_r as isize + dr) as usize,
                (center_c as isize + dc) as usize,
                dark,
                modules,
                is_function,
            );
        }
    }
}

fn reserve_format_areas(size: usize, modules: &mut [bool], is_function: &mut [bool]) {
    for i in 0..=8 {
        if i != 6 {
            set_fn_module(size, 8, i, false, modules, is_function);
            set_fn_module(size, i, 8, false, modules, is_function);
        }
    }
    for i in 0..8 {
        set_fn_module(size, 8, size - 1 - i, false, modules, is_function);
        set_fn_module(size, size - 1 - i, 8, false, modules, is_function);
    }
    set_fn_module(size, size - 8, 8, true, modules, is_function);
}

fn draw_format_bits(size: usize, mask: u8, modules: &mut [bool]) {
    // EC Level M has 2-bit indicator 0b00, so 5-bit format data equals `mask`.
    let data = u16::from(mask & 0b111);
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if ((rem >> (i + 10)) & 1) != 0 {
            rem ^= QR_FORMAT_POLY << i;
        }
    }
    let format_word = ((data << 10) | rem) ^ QR_FORMAT_MASK;
    let flag = |idx: u32| ((format_word >> idx) & 1) != 0;

    for i in 0..6 {
        let dark = flag(i as u32);
        modules[i * size + 8] = dark;
        modules[8 * size + (size - 1 - i)] = dark;
    }
    let dark_at_6 = flag(6);
    modules[7 * size + 8] = dark_at_6;
    modules[8 * size + (size - 7)] = dark_at_6;

    let dark_at_7 = flag(7);
    modules[8 * size + 8] = dark_at_7;
    modules[8 * size + (size - 8)] = dark_at_7;

    let dark_at_8 = flag(8);
    modules[8 * size + 7] = dark_at_8;
    modules[(size - 7) * size + 8] = dark_at_8;

    for i in 9..15 {
        let dark = flag(i as u32);
        modules[8 * size + (14 - i)] = dark;
        modules[(size - 15 + i) * size + 8] = dark;
    }
    modules[(size - 8) * size + 8] = true;
}

fn place_data_bits(size: usize, codewords: &[u8], modules: &mut [bool], is_function: &[bool]) {
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0;
    let mut upward = true;
    let mut right = size as isize - 1;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let row = if upward { size - 1 - step } else { step };
            for dx in 0..=1_isize {
                let col = (right - dx) as usize;
                let idx = row * size + col;
                if !is_function[idx] {
                    let bit = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = bit;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(size: usize, mask: u8, modules: &mut [bool], is_function: &[bool]) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if is_function[idx] {
                continue;
            }
            let invert = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => (r / 2 + c / 3) % 2 == 0,
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn penalty_score(size: usize, modules: &[bool]) -> u32 {
    let mut penalty = 0_u32;

    // Rule 1: runs of 5+ same-color modules in rows and columns
    for r in 0..size {
        penalty += line_run_penalty((0..size).map(|c| modules[r * size + c]));
    }
    for c in 0..size {
        penalty += line_run_penalty((0..size).map(|r| modules[r * size + c]));
    }

    // Rule 2: 2x2 same-color blocks
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let v = modules[r * size + c];
            if v == modules[r * size + c + 1]
                && v == modules[(r + 1) * size + c]
                && v == modules[(r + 1) * size + c + 1]
            {
                penalty += 3;
            }
        }
    }

    // Rule 4: dark/light balance
    let dark = modules.iter().filter(|&&m| m).count();
    let total = modules.len();
    let percent = (dark * 100) / total;
    penalty += (percent.abs_diff(50) / 5) as u32 * 10;

    penalty
}

fn line_run_penalty(mut iter: impl Iterator<Item = bool>) -> u32 {
    let Some(mut prev) = iter.next() else {
        return 0;
    };
    let mut run = 1_u32;
    let mut score = 0_u32;
    for cur in iter {
        if cur == prev {
            run += 1;
            if run == 5 {
                score += 3;
            } else if run > 5 {
                score += 1;
            }
        } else {
            prev = cur;
            run = 1;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_device_login_url_to_valid_qr_matrix_and_image() {
        let url = "https://www.google.com/device?user_code=ABCD-EFGH";
        let qr = QrMatrix::encode(url.as_bytes()).unwrap_or_else(|| panic!("QR encode failed"));
        // 49 bytes fits in Version 4-M (33x33, capacity 62 bytes).
        assert_eq!(qr.size, 33);
        // Top-left finder center and dark module must be dark.
        assert!(qr.is_dark(0, 0));
        assert!(qr.is_dark(3, 3));
        assert!(!qr.is_dark(1, 1));
        assert!(qr.is_dark(qr.size - 8, 8));

        let img = qr.to_rgba_image(4);
        assert_eq!(img.width(), ((33 + 8) * 4) as u32);
        assert_eq!(img.height(), ((33 + 8) * 4) as u32);
        // Quiet zone corner pixel is pure white.
        assert_eq!(*img.get_pixel(0, 0), Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn encodes_across_versions_1_to_6_and_rejects_oversized() {
        assert_eq!(
            QrMatrix::encode(b"HELLO").map(|q| q.size),
            Some(21)
        );
        assert_eq!(
            QrMatrix::encode(&[b'A'; 100]).map(|q| q.size),
            Some(41)
        );
        assert!(QrMatrix::encode(&[b'A'; 120]).is_none());
    }
}
