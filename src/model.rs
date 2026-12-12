#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PowerProfile {
    pub ac_cpu_max: u32,
    pub dc_cpu_max: u32,
    pub ac_epp: u32,
    pub dc_epp: u32,
}

impl PowerProfile {
    pub const PRESETS: [Self; 3] = [
        Self {
            ac_cpu_max: 100,
            dc_cpu_max: 100,
            ac_epp: 40,
            dc_epp: 70,
        },
        Self {
            ac_cpu_max: 100,
            dc_cpu_max: 100,
            ac_epp: 10,
            dc_epp: 45,
        },
        Self {
            ac_cpu_max: 99,
            dc_cpu_max: 85,
            ac_epp: 75,
            dc_epp: 90,
        },
    ];

    pub fn from_values(values: [u32; 4]) -> Option<Self> {
        let [ac_cpu_max, dc_cpu_max, ac_epp, dc_epp] = values;
        if !(50..=100).contains(&ac_cpu_max)
            || !(50..=100).contains(&dc_cpu_max)
            || ac_epp > 100
            || dc_epp > 100
        {
            return None;
        }
        Some(Self {
            ac_cpu_max,
            dc_cpu_max,
            ac_epp,
            dc_epp,
        })
    }

    pub const fn values(self) -> [u32; 4] {
        [self.ac_cpu_max, self.dc_cpu_max, self.ac_epp, self.dc_epp]
    }
}

pub const TEMPERATURES: [u32; 5] = [5800, 6000, 6500, 6800, 0];

/// Approximate relative channel gains around the neutral 6500 K reference.
pub fn white_point(kelvin: u32) -> Option<[f64; 3]> {
    if !(5500..=7500).contains(&kelvin) {
        return None;
    }
    fn channels(t: f64) -> [f64; 3] {
        let red = if t <= 66.0 {
            255.0
        } else {
            329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2)
        };
        let green = if t <= 66.0 {
            99.470_802_586_1 * t.ln() - 161.119_568_166_1
        } else {
            288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
        };
        let blue = if t >= 66.0 {
            255.0
        } else {
            138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
        };
        [red.min(255.0), green.min(255.0), blue.min(255.0)]
    }

    let current = channels(f64::from(kelvin) / 100.0);
    let neutral = channels(65.0);
    let relative = std::array::from_fn::<_, 3, _>(|i| current[i] / neutral[i]);
    let peak = relative.into_iter().fold(1.0_f64, f64::max);
    Some(relative.map(|gain| gain / peak))
}

/// Three big-endian, 256-entry, 16-bit VCGT lookup tables.
pub fn read_vcgt(profile: &[u8]) -> Option<[[u16; 256]; 3]> {
    fn word(bytes: &[u8], offset: usize) -> Option<usize> {
        Some(u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
    }

    if profile.len() > 5_000_000
        || profile.get(36..40)? != b"acsp"
        || profile.get(12..20)? != b"mntrRGB "
    {
        return None;
    }
    let count = word(profile, 128)?;
    if count > 128 {
        return None;
    }
    let entries = profile.get(132..132 + 12 * count)?;
    let tag = entries
        .chunks_exact(12)
        .find(|entry| &entry[..4] == b"vcgt")?;
    let offset = word(tag, 4)?;
    let length = word(tag, 8)?;
    let table = profile.get(offset..offset.checked_add(length)?)?;
    if table.len() != 1554 || &table[..18] != b"vcgt\0\0\0\0\0\0\0\0\0\x03\x01\0\0\x02" {
        return None;
    }
    let ramp = std::array::from_fn(|channel| {
        std::array::from_fn(|index| {
            let position = 18 + 2 * (channel * 256 + index);
            u16::from_be_bytes([table[position], table[position + 1]])
        })
    });
    ramp.iter()
        .all(|channel| {
            channel[0] <= 8192
                && channel[255] >= 32768
                && channel.windows(2).all(|pair| pair[0] <= pair[1])
        })
        .then_some(ramp)
}

pub const POINTS: usize = 15;
pub const MAX_DUTY: u8 = 229;
const FULL_DUTY_BY: u8 = 85;
const OEM_HOT_TEMPERATURE: u8 = 75;
const OEM_HOT_DUTY: u8 = 226;
const OEM_RAMP_TEMPERATURE: u8 = 71;
const OEM_RAMP_DUTY: u8 = 146;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(windows, derive(serde::Serialize, serde::Deserialize))]
pub struct FanPoint {
    pub temperature: u8,
    pub duty: u8,
}
pub type Curve = [FanPoint; POINTS];

fn curve_shape(curve: &Curve) -> Option<(usize, usize)> {
    let slots = curve
        .iter()
        .rposition(|p| *p != FanPoint::default())
        .map_or(0, |index| index + 1);
    if slots < 2 {
        return None;
    }
    let points = &curve[..slots];
    if points
        .iter()
        .any(|p| p.temperature > 100 || p.duty > MAX_DUTY)
        || points[1..].contains(&FanPoint::default())
        || points
            .windows(2)
            .any(|p| p[0].temperature > p[1].temperature)
    {
        return None;
    }
    // The EC keeps spare slots at the last temperature, with individual duty values.
    let last = points[slots - 1].temperature;
    let terminal = points.partition_point(|point| point.temperature < last);
    if terminal == 0
        || points[..=terminal].windows(2).any(|p| {
            p[0].duty > p[1].duty || (p[0].temperature == p[1].temperature && p[0] != p[1])
        })
        || points[terminal..]
            .iter()
            .any(|point| point.duty < points[terminal - 1].duty)
    {
        return None;
    }
    Some((terminal + 1, slots))
}

pub fn curve_len(curve: &Curve) -> Option<usize> {
    curve_shape(curve).map(|(len, _)| len)
}

fn holds_duty(points: &[FanPoint], len: usize, temperature: u8, duty: u8) -> bool {
    points[..len]
        .iter()
        .position(|p| p.temperature <= temperature && p.duty >= duty)
        .is_some_and(|index| points[index..].iter().all(|p| p.duty >= duty))
}

pub fn can_activate_curve(curve: &Curve) -> bool {
    let Some((len, slots)) = curve_shape(curve) else {
        return false;
    };
    let points = &curve[..slots];
    // The validated FB0F OEM table holds 226–227 PWM from 75 °C.
    holds_duty(points, len, OEM_HOT_TEMPERATURE, OEM_HOT_DUTY)
        || holds_duty(points, len, FULL_DUTY_BY, MAX_DUTY)
}

fn terminal_temperature_limit(earlier: &[FanPoint], current: u8) -> u8 {
    // When delaying the last point, keep the hot end of the verified FB0F OEM
    // curve: PWM 146 at 71 °C and at least PWM 226 from 75 °C.
    if !holds_duty(earlier, earlier.len(), OEM_RAMP_TEMPERATURE, OEM_RAMP_DUTY) {
        return current;
    }
    let limit = if holds_duty(earlier, earlier.len(), OEM_HOT_TEMPERATURE, OEM_HOT_DUTY) {
        FULL_DUTY_BY
    } else {
        OEM_HOT_TEMPERATURE
    };
    current.max(limit)
}

pub fn safe_curve(before: &Curve, after: &Curve) -> bool {
    let Some((len, slots)) = curve_shape(before) else {
        return false;
    };
    if curve_shape(after) != Some((len, slots)) {
        return false;
    }
    let terminal = len - 1;
    let terminal_limit =
        terminal_temperature_limit(&after[..terminal], before[terminal].temperature);
    holds_duty(&after[..slots], len, FULL_DUTY_BY, MAX_DUTY)
        && after[terminal].temperature <= terminal_limit
        && before[..slots]
            .iter()
            .zip(after)
            .enumerate()
            .all(|(index, (old, new))| {
                new.duty >= old.duty && (index >= terminal || new.temperature <= old.temperature)
            })
}

pub fn move_curve_point(
    original: &Curve,
    draft: &mut Curve,
    index: usize,
    temperature: u8,
    duty: u8,
) -> bool {
    let Some((len, slots)) = curve_shape(original) else {
        return false;
    };
    if curve_shape(draft) != Some((len, slots)) || index >= len {
        return false;
    }
    let end = if index + 1 == len { slots } else { index + 1 };
    let previous = index.checked_sub(1).map(|p| draft[p]);
    let next = (index + 1 < len).then(|| draft[index + 1]);
    let min_t = previous.map_or(0, |p| p.temperature.saturating_add(1));
    let max_t = next.map_or_else(
        || terminal_temperature_limit(&draft[..index], original[index].temperature),
        |p| {
            original[index]
                .temperature
                .min(p.temperature.saturating_sub(1))
        },
    );
    let min_d = original[index..end]
        .iter()
        .map(|p| p.duty)
        .max()
        .unwrap_or(0)
        .max(previous.map_or(0, |p| p.duty));
    let max_d = draft[end..slots]
        .iter()
        .map(|p| p.duty)
        .min()
        .unwrap_or(MAX_DUTY);
    if min_t > max_t || min_d > max_d {
        return false;
    }
    let next_point = FanPoint {
        temperature: temperature.clamp(min_t, max_t),
        duty: duty.clamp(min_d, max_d),
    };
    if next_point == draft[index] {
        return false;
    }
    draft[index..end].fill(next_point);
    true
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FirmwareProfile {
    Se4Fb0f,
}

#[cfg(windows)]
impl FirmwareProfile {
    pub fn detect(
        manufacturer: &str,
        model: &str,
        sku: &str,
        bios: &str,
        cpu: &str,
    ) -> Option<Self> {
        let manufacturer = manufacturer.trim().to_ascii_uppercase();
        let model = model.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        (matches!(
            manufacturer.as_str(),
            "GIGABYTE" | "GIGABYTE TECHNOLOGY CO., LTD."
        ) && ["AORUS 5 SE", "AORUS 5 SE4"]
            .iter()
            .any(|name| model.eq_ignore_ascii_case(name))
            && sku.trim().eq_ignore_ascii_case("RX5MSE")
            && bios.trim().eq_ignore_ascii_case("FB0F")
            && cpu
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|token| token.eq_ignore_ascii_case("i7-12700H")))
        .then_some(Self::Se4Fb0f)
    }

    pub const fn wmi_classes(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Se4Fb0f => ("OpenGCC_SE4_Get", "OpenGCC_SE4_Set", "OpenGCC_SE4_Event"),
        }
    }

    pub const fn vendor_brightness(self, usage: (u16, u16)) -> bool {
        match self {
            Self::Se4Fb0f => matches!(usage, (0xff02, 1)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    Fan,
    Display,
    Ai,
    Wifi,
    BrightnessDown,
    BrightnessUp,
    Touchpad,
    KeyboardLight,
}

pub fn hid_action(report: &[u8]) -> Option<Hotkey> {
    match report {
        [4, 0, 0, 0x84] => Some(Hotkey::Fan),
        [4, 0, 0, 0x80] => Some(Hotkey::Display),
        [4, 0, 0, 0x88] => Some(Hotkey::Ai),
        [4, 0, 0, 0x7c] => Some(Hotkey::Wifi),
        [4, 0, 0, 0x7d] => Some(Hotkey::BrightnessDown),
        [4, 0, 0, 0x7e] => Some(Hotkey::BrightnessUp),
        [4, 0, 0, 0x81] => Some(Hotkey::Touchpad),
        [4, 1, 0 | 24 | 25 | 32 | 50, 0] | [4, 9, 2, 0..=2] | [4, 0xa0, 0, 0 | 24 | 32 | 50] => {
            Some(Hotkey::KeyboardLight)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_ranges_are_bounded_on_both_power_sources() {
        for profile in PowerProfile::PRESETS {
            assert_eq!(PowerProfile::from_values(profile.values()), Some(profile));
        }
        for values in [
            [49, 100, 0, 0],
            [100, 101, 0, 0],
            [100, 100, 101, 0],
            [100, 100, 0, 101],
        ] {
            assert_eq!(PowerProfile::from_values(values), None);
        }
    }

    #[test]
    fn color_control_does_not_amplify_the_reference_ramp() {
        assert_eq!(white_point(6500), Some([1.0; 3]));
        assert!(white_point(TEMPERATURES[0]).unwrap()[2] < 1.0);
        assert!(white_point(TEMPERATURES[3]).unwrap()[0] < 1.0);
        for kelvin in 5500..=7500 {
            assert!(
                white_point(kelvin)
                    .unwrap()
                    .iter()
                    .all(|gain| (0.8..=1.0).contains(gain))
            );
        }
        assert!(white_point(0).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn firmware_profile_requires_verified_sku_bios_and_processor() {
        let profile = |model, sku, bios, cpu| {
            FirmwareProfile::detect("GIGABYTE Technology Co., Ltd.", model, sku, bios, cpu)
        };
        let cpu = "12th Gen Intel Core i7-12700H";
        assert_eq!(
            profile(" AORUS  5 SE4 ", "rx5mse", "FB0F", cpu),
            Some(FirmwareProfile::Se4Fb0f)
        );
        assert_eq!(
            profile("AORUS 5 SE", "RX5MSE", "FB0F", cpu),
            Some(FirmwareProfile::Se4Fb0f)
        );
        assert_eq!(profile("AORUS 5 SE4", "RX5MSE", "FB99", cpu), None);
        assert_eq!(profile("AORUS 5 SE4", "", "FB0F", cpu), None);
        assert_eq!(profile("AORUS 5 SE4", "RX5MVE", "FB0F", cpu), None);
        assert_eq!(profile("AORUS 5 SE", "RX5MSE", "FB0E", cpu), None);
        assert_eq!(profile("AORUS 5 SE", "RX5MSE", "FB0F", "i7-13700H"), None);
        assert_eq!(profile("AORUS 15 SE4", "RX5MSE", "FB0F", cpu), None);
        assert_eq!(
            FirmwareProfile::detect("Other", "AORUS 5 SE4", "RX5MSE", "FB0F", cpu),
            None
        );
    }

    #[test]
    fn fan_curve_preserves_slot_count_and_increases_cooling() {
        let mut current = Curve::default();
        current[0] = FanPoint {
            temperature: 35,
            duty: 60,
        };
        current[1] = FanPoint {
            temperature: 60,
            duty: 135,
        };
        current[2] = FanPoint {
            temperature: 90,
            duty: 229,
        };
        let mut safer = current;
        safer[1].duty = 160;
        safer[2].temperature = 83;
        assert!(safe_curve(&current, &safer));
        assert!(!safe_curve(&current, &current));
        safer[1].duty = 100;
        assert!(!safe_curve(&current, &safer));
        safer[1].duty = 160;
        safer[3] = FanPoint {
            temperature: 90,
            duty: 229,
        };
        assert!(!safe_curve(&current, &safer));
        safer[1] = FanPoint {
            temperature: 30,
            duty: 160,
        };
        assert!(!safe_curve(&current, &safer));
    }

    #[test]
    fn dragging_a_curve_point_preserves_the_firmware_envelope() {
        let mut baseline = Curve::default();
        baseline[0] = FanPoint {
            temperature: 30,
            duty: 70,
        };
        baseline[1] = FanPoint {
            temperature: 60,
            duty: 130,
        };
        baseline[2] = FanPoint {
            temperature: 85,
            duty: MAX_DUTY,
        };
        let mut draft = baseline;
        assert!(move_curve_point(&baseline, &mut draft, 1, 21, 100));
        assert_eq!(
            draft[1],
            FanPoint {
                temperature: 31,
                duty: 130
            }
        );
        assert!(move_curve_point(&baseline, &mut draft, 1, 80, 190));
        assert_eq!(
            draft[1],
            FanPoint {
                temperature: 60,
                duty: 190
            }
        );
        assert!(safe_curve(&baseline, &draft));
        assert!(!move_curve_point(&baseline, &mut draft, 3, 80, 190));
    }

    #[test]
    fn gcc_terminal_padding_is_part_of_the_safe_curve() {
        let terminal = FanPoint {
            temperature: 75,
            duty: 226,
        };
        let mut current = [terminal; POINTS];
        for (point, (temperature, duty)) in
            current
                .iter_mut()
                .zip([(19, 0), (36, 0), (50, 9), (59, 38), (65, 84), (71, 146)])
        {
            *point = FanPoint { temperature, duty };
        }
        current[6].duty = 227;
        assert_eq!(curve_len(&current), Some(7));
        assert!(can_activate_curve(&current));
        assert!(!safe_curve(&current, &current));
        let mut too_low = current;
        too_low[14].duty = 225;
        assert!(!can_activate_curve(&too_low));
        let mut draft = current;
        draft[6].duty = MAX_DUTY;
        assert!(!safe_curve(&current, &draft));
        draft = current;
        assert!(move_curve_point(&current, &mut draft, 6, 74, MAX_DUTY));
        assert!(safe_curve(&current, &draft));
        assert!(draft[6..].iter().all(|point| *point == draft[6]));
        draft[14] = FanPoint::default();
        assert!(!safe_curve(&current, &draft));
        assert_eq!(curve_len(&Curve::default()), None);
    }

    #[test]
    fn terminal_point_can_return_to_oem_temperature_without_weakening_the_hot_ramp() {
        let baseline = std::array::from_fn(|index| {
            let (temperature, duty) = [(18, 0), (35, 0), (50, 6), (58, 36), (64, 82), (70, 146)]
                .get(index)
                .copied()
                .unwrap_or((74, MAX_DUTY));
            FanPoint { temperature, duty }
        });
        let mut draft = baseline;
        assert!(move_curve_point(&baseline, &mut draft, 6, 90, MAX_DUTY));
        assert_eq!(&draft[..6], &baseline[..6]);
        assert!(
            draft[6..]
                .iter()
                .all(|p| p.temperature == 75 && p.duty == MAX_DUTY)
        );
        assert!(safe_curve(&baseline, &draft));

        draft[6..].iter_mut().for_each(|p| p.temperature = 76);
        assert!(!safe_curve(&baseline, &draft));
        let mut weaker = baseline;
        weaker[5].duty = 145;
        let mut draft = weaker;
        assert!(!move_curve_point(&weaker, &mut draft, 6, 75, MAX_DUTY));
        draft[6..].iter_mut().for_each(|p| p.temperature = 75);
        assert!(!safe_curve(&weaker, &draft));

        let mut draft = baseline;
        assert!(move_curve_point(&baseline, &mut draft, 5, 70, OEM_HOT_DUTY));
        assert!(move_curve_point(&baseline, &mut draft, 6, 90, MAX_DUTY));
        assert_eq!(draft[6].temperature, FULL_DUTY_BY);
        assert!(safe_curve(&baseline, &draft));
    }

    #[test]
    fn vcgt_parser_checks_layout_endianness_and_bounds() {
        let mut icc = vec![0u8; 144 + 1554];
        icc[12..20].copy_from_slice(b"mntrRGB ");
        icc[36..40].copy_from_slice(b"acsp");
        icc[128..132].copy_from_slice(&1u32.to_be_bytes());
        icc[132..136].copy_from_slice(b"vcgt");
        icc[136..140].copy_from_slice(&144u32.to_be_bytes());
        icc[140..144].copy_from_slice(&1554u32.to_be_bytes());
        icc[144..162].copy_from_slice(b"vcgt\0\0\0\0\0\0\0\0\0\x03\x01\0\0\x02");
        for (i, sample) in icc[162..].chunks_exact_mut(2).enumerate() {
            sample.copy_from_slice(&((i % 256) as u16 * 257).to_be_bytes());
        }
        assert_eq!(read_vcgt(&icc).unwrap()[2][255], 65535);
        assert!(read_vcgt(&icc[..icc.len() - 1]).is_none());
        icc[136..140].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_vcgt(&icc).is_none());
    }
}
