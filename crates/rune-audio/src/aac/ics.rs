//! AAC-LC Individual Channel Stream (ICS), pulse data, TNS, PNS, and joint stereo
//! (ISO/IEC 14496-3 §§4.5.2.3, 4.6.3–4.6.4, 4.6.8–4.6.9, 4.6.13).

use core::f64::consts::FRAC_PI_2;

use super::codebooks::{
    Codebooks, INTENSITY_HCB, INTENSITY_HCB2, NOISE_HCB, RESERVED_HCB, SCF_TREE_IDX, SubbandInfo,
    ZERO_HCB,
};
use super::imdct::{FRAME_SAMPLES, WindowSequence, WindowShape, sin_cos_f64, sqrt_f64};
use super::{AacError, BitReader};

/// Maximum number of short windows (and window groups) per AAC-LC frame.
pub(super) const MAX_WINDOWS: usize = 8;
/// Upper bound on scalefactor bands per window group (maximum standard count is 51).
pub(super) const MAX_SFBS: usize = 64;
const TNS_MAX_FILTERS: usize = 3;
const TNS_MAX_ORDER_LONG: usize = 12;
const TNS_MAX_ORDER_SHORT: usize = 7;
const PNS_SEED: u32 = 0x1f2e_3d4c;

/// Deterministic Numerical Recipes LCG used for Perceptual Noise Substitution (PNS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Lcg {
    state: u32,
}

impl Lcg {
    /// Creates a new generator initialized to the canonical AAC-LC PNS seed (`0x1f2e_3d4c`).
    #[inline]
    pub(super) const fn new() -> Self {
        Self { state: PNS_SEED }
    }

    #[inline]
    fn next_i32(&mut self) -> i32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.state as i32
    }
}

/// Decoded `ics_info` side information for one channel frame.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct IcsInfo {
    pub(super) window_sequence: WindowSequence,
    pub(super) window_shape: WindowShape,
    pub(super) scale_factor_grouping: [bool; MAX_WINDOWS - 1],
    group_start: [u8; MAX_WINDOWS],
    pub(super) window_groups: usize,
    pub(super) num_windows: usize,
    pub(super) max_sfb: usize,
    pub(super) long_win: bool,
}

impl IcsInfo {
    /// Parses `ics_info` (ISO/IEC 14496-3 Table 4.6) for AAC-LC (`audioObjectType == 2`).
    pub(super) fn decode(
        &mut self,
        br: &mut BitReader<'_>,
        sb: SubbandInfo,
    ) -> Result<(), AacError> {
        if br.read_bit()? != 0 {
            return Err(AacError::InvalidData);
        }
        self.window_sequence = WindowSequence::from_bits(br.read_bits(2)?);
        self.window_shape = if br.read_bit()? != 0 {
            WindowShape::Kbd
        } else {
            WindowShape::Sine
        };
        self.scale_factor_grouping = [false; MAX_WINDOWS - 1];
        self.group_start = [0; MAX_WINDOWS];
        self.window_groups = 1;

        if self.window_sequence == WindowSequence::EightShort {
            self.long_win = false;
            self.num_windows = MAX_WINDOWS;
            self.max_sfb = br.read_bits(4)? as usize;
            if self.max_sfb >= sb.short_bands.len() {
                return Err(AacError::InvalidData);
            }
            for i in 0..(MAX_WINDOWS - 1) {
                let grouped = br.read_bit()? != 0;
                self.scale_factor_grouping[i] = grouped;
                if !grouped {
                    self.group_start[self.window_groups] = (i + 1) as u8;
                    self.window_groups += 1;
                }
            }
        } else {
            self.long_win = true;
            self.num_windows = 1;
            self.max_sfb = br.read_bits(6)? as usize;
            if self.max_sfb >= sb.long_bands.len() {
                return Err(AacError::InvalidData);
            }
            // Main-profile / LTP prediction is forbidden in AAC-LC.
            if br.read_bit()? != 0 {
                return Err(AacError::UnsupportedFormat);
            }
        }
        Ok(())
    }

    #[inline]
    fn group_bounds(&self, group: usize) -> (usize, usize) {
        let start = usize::from(self.group_start[group]);
        let end = if group + 1 >= self.window_groups {
            self.num_windows
        } else {
            usize::from(self.group_start[group + 1])
        };
        (start, end)
    }

    #[inline]
    pub(super) const fn bands(&self, sb: SubbandInfo) -> &'static [u16] {
        if self.long_win {
            sb.long_bands
        } else {
            sb.short_bands
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Pulse {
    count: usize,
    start_sfb: usize,
    offset: [u8; 4],
    amp: [u8; 4],
}

impl Pulse {
    fn read(
        br: &mut BitReader<'_>,
        bands: &[u16],
        max_sfb: usize,
        sfb_cb: &[u8],
    ) -> Result<Self, AacError> {
        let count = (br.read_bits(2)? as usize) + 1;
        let start_sfb = br.read_bits(6)? as usize;
        if max_sfb >= bands.len() || max_sfb > sfb_cb.len() || start_sfb >= max_sfb {
            return Err(AacError::InvalidData);
        }
        let limit = usize::from(bands[max_sfb]).min(FRAME_SAMPLES);
        let mut offset = [0u8; 4];
        let mut amp = [0u8; 4];
        let mut pos = usize::from(bands[start_sfb]);
        let mut sfb = start_sfb;
        for i in 0..count {
            offset[i] = br.read_bits(5)? as u8;
            amp[i] = br.read_bits(4)? as u8;
            pos = pos
                .checked_add(usize::from(offset[i]))
                .ok_or(AacError::InvalidData)?;
            if pos >= limit {
                return Err(AacError::InvalidData);
            }
            while sfb + 1 < max_sfb && pos >= usize::from(bands[sfb + 1]) {
                sfb += 1;
            }
            if matches!(sfb_cb[sfb], NOISE_HCB | INTENSITY_HCB | INTENSITY_HCB2) {
                return Err(AacError::InvalidData);
            }
        }
        Ok(Self {
            count,
            start_sfb,
            offset,
            amp,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TnsFilter {
    length: u8,
    order: u8,
    direction: bool,
    lpc: [f32; TNS_MAX_ORDER_LONG],
}

impl TnsFilter {
    fn read(
        &mut self,
        br: &mut BitReader<'_>,
        long_win: bool,
        coef_res: bool,
        max_order: usize,
    ) -> Result<(), AacError> {
        self.length = br.read_bits(if long_win { 6 } else { 4 })? as u8;
        let order = br.read_bits(if long_win { 5 } else { 3 })? as usize;
        if order > max_order {
            return Err(AacError::InvalidData);
        }
        self.order = order as u8;
        if order == 0 {
            return Ok(());
        }
        self.direction = br.read_bit()? != 0;
        let compress = br.read_bit()? != 0;
        let bits = (if coef_res { 4u32 } else { 3u32 }) - u32::from(compress);
        let sign_mask = 1u8 << (bits - 1);
        let neg_mask = !((1u8 << bits) - 1);
        let fac_base = if coef_res { 8.0 } else { 4.0 };
        let iqfac = (fac_base - 0.5) / FRAC_PI_2;
        let iqfac_m = (fac_base + 0.5) / FRAC_PI_2;

        let mut refl = [0.0f64; TNS_MAX_ORDER_LONG];
        for slot in &mut refl[..order] {
            let raw = br.read_bits(bits)? as u8;
            let signed = if (raw & sign_mask) != 0 {
                (raw | neg_mask) as i8
            } else {
                raw as i8
            };
            let c = f64::from(signed);
            let angle = if c >= 0.0 { c / iqfac } else { c / iqfac_m };
            *slot = sin_cos_f64(angle).0;
        }

        // Convert reflection coefficients to direct-form LPC coefficients (ISO/IEC 14496-3 §4.6.9.3).
        let mut a = [0.0f64; TNS_MAX_ORDER_LONG];
        let mut b = [0.0f64; TNS_MAX_ORDER_LONG];
        for m in 1..=order {
            for i in 1..m {
                b[i - 1] = a[i - 1] + refl[m - 1] * a[m - i - 1];
            }
            a[..(m - 1)].copy_from_slice(&b[..(m - 1)]);
            a[m - 1] = refl[m - 1];
        }
        for i in 0..order {
            self.lpc[i] = a[i] as f32;
        }
        Ok(())
    }
}

/// Decoded Temporal Noise Shaping (TNS) all-pole filter bank for one channel frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tns {
    n_filt: [u8; MAX_WINDOWS],
    filters: [[TnsFilter; TNS_MAX_FILTERS]; MAX_WINDOWS],
}

impl Tns {
    fn read(br: &mut BitReader<'_>, info: &IcsInfo) -> Result<Option<Self>, AacError> {
        if br.read_bit()? == 0 {
            return Ok(None);
        }
        let max_order = if info.long_win {
            TNS_MAX_ORDER_LONG
        } else {
            TNS_MAX_ORDER_SHORT
        };
        let mut n_filt = [0u8; MAX_WINDOWS];
        let mut filters = [[TnsFilter::default(); TNS_MAX_FILTERS]; MAX_WINDOWS];
        for w in 0..info.num_windows {
            let count = br.read_bits(if info.long_win { 2 } else { 1 })? as usize;
            n_filt[w] = count as u8;
            let coef_res = count != 0 && br.read_bit()? != 0;
            for f in 0..count {
                filters[w][f].read(br, info.long_win, coef_res, max_order)?;
            }
        }
        Ok(Some(Self { n_filt, filters }))
    }

    /// Applies the TNS all-pole LPC synthesis filters in place to `coeffs[..1024]`.
    pub(super) fn apply(&self, info: &IcsInfo, sb: SubbandInfo, coeffs: &mut [f32]) {
        let bands = info.bands(sb);
        let max_cap = if info.long_win {
            sb.tns_max_long
        } else {
            sb.tns_max_short
        };
        let tns_max_bands = max_cap.min(info.max_sfb);

        for w in 0..info.num_windows {
            let mut bottom = bands.len() - 1;
            let count = usize::from(self.n_filt[w]);
            for f in 0..count {
                let filt = &self.filters[w][f];
                let top = bottom;
                bottom = top.saturating_sub(usize::from(filt.length));
                let order = usize::from(filt.order);
                if order == 0 {
                    continue;
                }
                let start = w * 128 + usize::from(bands[bottom.min(tns_max_bands)]);
                let end = w * 128 + usize::from(bands[top.min(tns_max_bands)]);
                if start >= end {
                    continue;
                }
                if !filt.direction {
                    for i in start..end {
                        let limit = order.min(i - start);
                        for j in 0..limit {
                            coeffs[i] -= coeffs[i - j - 1] * filt.lpc[j];
                        }
                    }
                } else {
                    for i in (start..end).rev() {
                        let limit = order.min(end - 1 - i);
                        for j in 0..limit {
                            coeffs[i] -= coeffs[i + j + 1] * filt.lpc[j];
                        }
                    }
                }
            }
        }
    }
}

/// Per-frame decoded scratch state for one Individual Channel Stream.
#[derive(Clone, Debug)]
pub(super) struct IcsFrame {
    pub(super) info: IcsInfo,
    pub(super) sfb_cb: [[u8; MAX_SFBS]; MAX_WINDOWS],
    pub(super) scales: [[f32; MAX_SFBS]; MAX_WINDOWS],
    pub(super) tns: Option<Tns>,
}

impl IcsFrame {
    pub(super) fn new() -> Self {
        Self {
            info: IcsInfo::default(),
            sfb_cb: [[0; MAX_SFBS]; MAX_WINDOWS],
            scales: [[0.0; MAX_SFBS]; MAX_WINDOWS],
            tns: None,
        }
    }

    /// Parses and inverse-quantizes one `individual_channel_stream` into `coeffs[..1024]`.
    pub(super) fn decode(
        &mut self,
        br: &mut BitReader<'_>,
        cb: &Codebooks,
        lcg: &mut Lcg,
        sb: SubbandInfo,
        common_window: bool,
        coeffs: &mut [f32],
    ) -> Result<(), AacError> {
        let global_gain = br.read_bits(8)? as u8;
        if !common_window {
            self.info.decode(br, sb)?;
        }
        self.decode_section_data(br)?;
        self.decode_scale_factors(br, cb, global_gain)?;

        let bands = self.info.bands(sb);
        let pulse = if br.read_bit()? != 0 {
            if !self.info.long_win {
                return Err(AacError::InvalidData);
            }
            Some(Pulse::read(br, bands, self.info.max_sfb, &self.sfb_cb[0])?)
        } else {
            None
        };

        self.tns = Tns::read(br, &self.info)?;
        // SSR gain control is not permitted in AAC-LC.
        if br.read_bit()? != 0 {
            return Err(AacError::UnsupportedFormat);
        }

        self.decode_spectrum(br, cb, lcg, bands, pulse, coeffs)
    }

    fn decode_section_data(&mut self, br: &mut BitReader<'_>) -> Result<(), AacError> {
        let sect_bits = if self.info.long_win { 5u32 } else { 3u32 };
        let sect_esc = (1usize << sect_bits) - 1;
        for g in 0..self.info.window_groups {
            let mut k = 0usize;
            while k < self.info.max_sfb {
                let hcb = br.read_bits(4)? as u8;
                if hcb == RESERVED_HCB {
                    return Err(AacError::InvalidData);
                }
                let mut len = 0usize;
                loop {
                    let inc = br.read_bits(sect_bits)? as usize;
                    len = len.checked_add(inc).ok_or(AacError::InvalidData)?;
                    if k + len > self.info.max_sfb {
                        return Err(AacError::InvalidData);
                    }
                    if inc < sect_esc {
                        break;
                    }
                }
                if len == 0 {
                    return Err(AacError::InvalidData);
                }
                self.sfb_cb[g][k..k + len].fill(hcb);
                k += len;
            }
        }
        Ok(())
    }

    fn decode_scale_factors(
        &mut self,
        br: &mut BitReader<'_>,
        cb: &Codebooks,
        global_gain: u8,
    ) -> Result<(), AacError> {
        let mut noise_pcm_flag = true;
        let mut scf_intensity = 155i16;
        let mut scf_noise = i16::from(global_gain) + 10;
        let mut scf_normal = i16::from(global_gain);

        for g in 0..self.info.window_groups {
            for sfb in 0..self.info.max_sfb {
                let hcb = self.sfb_cb[g][sfb];
                self.scales[g][sfb] = if hcb == ZERO_HCB {
                    0.0
                } else if hcb == INTENSITY_HCB || hcb == INTENSITY_HCB2 {
                    scf_intensity += (cb.decode_symbol(SCF_TREE_IDX, br)? as i16) - 60;
                    if scf_intensity < 0 || scf_intensity >= 256 {
                        return Err(AacError::InvalidData);
                    }
                    cb.intensity_scale(scf_intensity as usize)
                } else if hcb == NOISE_HCB {
                    if noise_pcm_flag {
                        noise_pcm_flag = false;
                        scf_noise += (br.read_bits(9)? as i16) - 256;
                    } else {
                        scf_noise += (cb.decode_symbol(SCF_TREE_IDX, br)? as i16) - 60;
                    }
                    if scf_noise < 0 || scf_noise >= 256 {
                        return Err(AacError::InvalidData);
                    }
                    cb.normal_scale(scf_noise as usize)
                } else {
                    scf_normal += (cb.decode_symbol(SCF_TREE_IDX, br)? as i16) - 60;
                    if scf_normal < 0 || scf_normal >= 256 {
                        return Err(AacError::InvalidData);
                    }
                    cb.normal_scale(scf_normal as usize)
                };
            }
        }
        Ok(())
    }

    fn decode_spectrum(
        &self,
        br: &mut BitReader<'_>,
        cb: &Codebooks,
        lcg: &mut Lcg,
        bands: &[u16],
        pulse: Option<Pulse>,
        coeffs: &mut [f32],
    ) -> Result<(), AacError> {
        coeffs.fill(0.0);
        let mut quant = [0i16; FRAME_SAMPLES];
        let use_quant = pulse.is_some();

        for g in 0..self.info.window_groups {
            let (w0, w1) = self.info.group_bounds(g);
            for sfb in 0..self.info.max_sfb {
                let hcb = self.sfb_cb[g][sfb];
                if hcb == ZERO_HCB || hcb == INTENSITY_HCB || hcb == INTENSITY_HCB2 {
                    continue;
                }
                let start = usize::from(bands[sfb]);
                let end = usize::from(bands[sfb + 1]);
                let scale = self.scales[g][sfb];
                for w in w0..w1 {
                    let base = w * 128;
                    if hcb == NOISE_HCB {
                        decode_noise(lcg, scale, &mut coeffs[base + start..base + end]);
                    } else if use_quant {
                        decode_band_quant(br, cb, hcb, &mut quant[base + start..base + end])?;
                    } else {
                        decode_band_f32(br, cb, hcb, scale, &mut coeffs[base + start..base + end])?;
                    }
                }
            }
        }

        if let Some(pulse) = pulse {
            // Apply pulse offsets directly to integer quantized values before x^(4/3) scaling
            // (ISO/IEC 14496-3 §4.6.4).
            let mut k = usize::from(bands[pulse.start_sfb]);
            for i in 0..pulse.count {
                k += usize::from(pulse.offset[i]);
                let amp = i16::from(pulse.amp[i]);
                if quant[k] > 0 {
                    quant[k] = quant[k].checked_add(amp).ok_or(AacError::InvalidData)?;
                } else {
                    quant[k] = quant[k].checked_sub(amp).ok_or(AacError::InvalidData)?;
                }
            }
            for sfb in 0..self.info.max_sfb {
                let hcb = self.sfb_cb[0][sfb];
                if hcb == ZERO_HCB
                    || hcb == NOISE_HCB
                    || hcb == INTENSITY_HCB
                    || hcb == INTENSITY_HCB2
                {
                    continue;
                }
                let scale = self.scales[0][sfb];
                let start = usize::from(bands[sfb]);
                let end = usize::from(bands[sfb + 1]);
                for i in start..end {
                    let q = quant[i];
                    if q != 0 {
                        coeffs[i] = cb.dequant(q) * scale;
                    }
                }
            }
        }
        Ok(())
    }
}

fn decode_band_quant(
    br: &mut BitReader<'_>,
    cb: &Codebooks,
    hcb: u8,
    dst: &mut [i16],
) -> Result<(), AacError> {
    let tree = usize::from(hcb - 1);
    if hcb <= 4 {
        let signed = hcb <= 2;
        for chunk in dst.chunks_exact_mut(4) {
            let cw = cb.decode_symbol(tree, br)?;
            let raw = [cw / 27, (cw / 9) % 3, (cw / 3) % 3, cw % 3];
            for j in 0..4 {
                let mut v = if signed {
                    (raw[j] as i16) - 1
                } else {
                    raw[j] as i16
                };
                if !signed && v != 0 && br.read_bit()? != 0 {
                    v = -v;
                }
                chunk[j] = v;
            }
        }
    } else {
        for chunk in dst.chunks_exact_mut(2) {
            let (a, b) = decode_pair(br, cb, hcb, tree)?;
            chunk[0] = a;
            chunk[1] = b;
        }
    }
    Ok(())
}

fn decode_band_f32(
    br: &mut BitReader<'_>,
    cb: &Codebooks,
    hcb: u8,
    scale: f32,
    dst: &mut [f32],
) -> Result<(), AacError> {
    let tree = usize::from(hcb - 1);
    if hcb <= 4 {
        let signed = hcb <= 2;
        for chunk in dst.chunks_exact_mut(4) {
            let cw = cb.decode_symbol(tree, br)?;
            let raw = [cw / 27, (cw / 9) % 3, (cw / 3) % 3, cw % 3];
            for j in 0..4 {
                let mut v = if signed {
                    (raw[j] as i16) - 1
                } else {
                    raw[j] as i16
                };
                if !signed && v != 0 && br.read_bit()? != 0 {
                    v = -v;
                }
                if v != 0 {
                    chunk[j] = cb.dequant(v) * scale;
                }
            }
        }
    } else {
        for chunk in dst.chunks_exact_mut(2) {
            let (a, b) = decode_pair(br, cb, hcb, tree)?;
            if a != 0 {
                chunk[0] = cb.dequant(a) * scale;
            }
            if b != 0 {
                chunk[1] = cb.dequant(b) * scale;
            }
        }
    }
    Ok(())
}

#[inline]
fn decode_pair(
    br: &mut BitReader<'_>,
    cb: &Codebooks,
    hcb: u8,
    tree: usize,
) -> Result<(i16, i16), AacError> {
    let cw = cb.decode_symbol(tree, br)?;
    let modulus = match hcb {
        5 | 6 => 9u16,
        7 | 8 => 8u16,
        9 | 10 => 13u16,
        _ => 17u16,
    };
    let mut a = (cw / modulus) as i16;
    let mut b = (cw % modulus) as i16;
    if hcb <= 6 {
        return Ok((a - 4, b - 4));
    }
    let neg_a = a != 0 && br.read_bit()? != 0;
    let neg_b = b != 0 && br.read_bit()? != 0;
    if hcb == 11 {
        if a == 16 {
            a = read_escape(br)?;
        }
        if b == 16 {
            b = read_escape(br)?;
        }
    }
    if neg_a {
        a = -a;
    }
    if neg_b {
        b = -b;
    }
    Ok((a, b))
}

fn read_escape(br: &mut BitReader<'_>) -> Result<i16, AacError> {
    let mut n = 0u32;
    while br.read_bit()? != 0 {
        n += 1;
        if n >= 9 {
            return Err(AacError::InvalidData);
        }
    }
    let bits = n + 4;
    let val = (1u32 << bits) | br.read_bits(bits)?;
    i16::try_from(val).map_err(|_| AacError::InvalidData)
}

fn decode_noise(lcg: &mut Lcg, scale: f32, dst: &mut [f32]) {
    let mut energy = 0.0f64;
    for spec in dst.iter_mut() {
        let sample = f32::from((lcg.next_i32() >> 16) as i16);
        *spec = sample;
        let s64 = f64::from(sample);
        energy += s64 * s64;
    }
    if energy > 0.0 {
        let gain = (f64::from(scale) / sqrt_f64(energy)) as f32;
        for spec in dst.iter_mut() {
            *spec *= gain;
        }
    }
}

/// Applies Intensity Stereo, correlated PNS, and Mid/Side stereo decoding for a `common_window`
/// channel pair (ISO/IEC 14496-3 §§4.6.8.1–4.6.8.2 and §4.6.13.3).
pub(super) fn apply_joint_stereo(
    ics0: &IcsFrame,
    ics1: &IcsFrame,
    sb: SubbandInfo,
    ms_mask_present: u8,
    ms_used: &[[bool; MAX_SFBS]; MAX_WINDOWS],
    coeffs0: &mut [f32],
    coeffs1: &mut [f32],
) {
    let bands = ics0.info.bands(sb);
    let mut g = 0usize;
    for w in 0..ics0.info.num_windows {
        if w > 0 && !ics0.info.scale_factor_grouping[w - 1] {
            g += 1;
        }
        let base = w * 128;
        for sfb in 0..ics0.info.max_sfb {
            let start = base + usize::from(bands[sfb]);
            let end = base + usize::from(bands[sfb + 1]);
            let cb0 = ics0.sfb_cb[g][sfb];
            let cb1 = ics1.sfb_cb[g][sfb];
            let ms_active = ms_mask_present == 2 || (ms_mask_present == 1 && ms_used[g][sfb]);
            if cb1 == INTENSITY_HCB || cb1 == INTENSITY_HCB2 {
                let dir = if cb1 == INTENSITY_HCB {
                    1.0f32
                } else {
                    -1.0f32
                };
                let sign = if ms_active { -dir } else { dir };
                let scale = sign * ics1.scales[g][sfb];
                for (l, r) in coeffs0[start..end].iter().zip(&mut coeffs1[start..end]) {
                    *r = scale * *l;
                }
            } else if cb0 == NOISE_HCB && cb1 == NOISE_HCB && ms_active {
                let s0 = f64::from(ics0.scales[g][sfb]);
                if s0 > 0.0 {
                    let ratio = f64::from(ics1.scales[g][sfb]) / s0;
                    for (l, r) in coeffs0[start..end].iter().zip(&mut coeffs1[start..end]) {
                        *r = (f64::from(*l) * ratio) as f32;
                    }
                }
            } else if cb0 == NOISE_HCB || cb1 == NOISE_HCB {
                // Uncorrelated PNS bands do not undergo M/S rotation.
            } else if ms_active {
                for (m, s) in coeffs0[start..end].iter_mut().zip(&mut coeffs1[start..end]) {
                    let diff = *m - *s;
                    *m += *s;
                    *s = diff;
                }
            }
        }
    }
}

/// Skips an `ID_FIL` fill element, rejecting implicit SBR extensions (`EXT_SBR_DATA` `0xD` and
/// `EXT_SBR_DATA_CRC` `0xE`) with [`AacError::UnsupportedFormat`] (ISO/IEC 14496-3 Table 4.54).
pub(super) fn skip_fill_element(br: &mut BitReader<'_>) -> Result<(), AacError> {
    let mut count = br.read_bits(4)? as usize;
    if count == 15 {
        count = count + (br.read_bits(8)? as usize) - 1;
    }
    if count > 0 {
        let ext_type = br.read_bits(4)?;
        if ext_type == 0xD || ext_type == 0xE {
            return Err(AacError::UnsupportedFormat);
        }
        br.skip_bits(count * 8 - 4)?;
    }
    Ok(())
}
