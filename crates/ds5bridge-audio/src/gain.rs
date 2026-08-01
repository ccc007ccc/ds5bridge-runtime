//! DS5Bridge-owned audio trims.
//!
//! These are deliberately separate from the USB Audio Class Feature Unit
//! controls. A physical DualSense receives UAC volume requests and handles
//! them in firmware; these trims are an optional bridge-side calibration layer
//! whose default is exactly unity.

/// Lowest user trim: -24.00 dB.
pub const MIN_TRIM_MILLIBELS: i16 = -2_400;
/// Highest user trim: +12.00 dB (about 4x amplitude).
pub const MAX_TRIM_MILLIBELS: i16 = 1_200;
/// Front-end step: 0.50 dB.
pub const TRIM_STEP_MILLIBELS: i16 = 50;

/// Per-channel bridge calibration in millibels (1 mB = 0.01 dB).
///
/// Every zero is 0 dB / 1.0x. Keeping the wire value integral avoids a slider
/// round-tripping through JSON floats and slowly drifting away from unity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioTrim {
    /// Master speaker gain, applied before the optional per-channel trims.
    pub speaker_mb: i16,
    pub speaker_left_mb: i16,
    pub speaker_right_mb: i16,
    pub haptics_left_mb: i16,
    pub haptics_right_mb: i16,
    pub microphone_mb: i16,
}

impl AudioTrim {
    pub const UNITY: Self = Self {
        speaker_mb: 0,
        speaker_left_mb: 0,
        speaker_right_mb: 0,
        haptics_left_mb: 0,
        haptics_right_mb: 0,
        microphone_mb: 0,
    };

    /// Clamp untrusted control-plane values to the supported calibration
    /// range. Audio sample processing never has to branch on validity.
    pub fn clamped(self) -> Self {
        Self {
            speaker_mb: clamp(self.speaker_mb),
            speaker_left_mb: clamp(self.speaker_left_mb),
            speaker_right_mb: clamp(self.speaker_right_mb),
            haptics_left_mb: clamp(self.haptics_left_mb),
            haptics_right_mb: clamp(self.haptics_right_mb),
            microphone_mb: clamp(self.microphone_mb),
        }
    }
}

fn clamp(value: i16) -> i16 {
    value.clamp(MIN_TRIM_MILLIBELS, MAX_TRIM_MILLIBELS)
}

const Q16_ONE: i32 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FixedGain(i32);

impl FixedGain {
    const UNITY: Self = Self(Q16_ONE);

    fn from_millibels(value: i16) -> Self {
        if value == 0 {
            return Self::UNITY;
        }
        // A millibel is 0.01 dB, and amplitude gain is 10^(dB/20).
        // Floating point is used only when a control changes. The per-sample
        // path below is fixed point, deterministic and exactly bit-preserving
        // at unity.
        let linear = 10f64.powf(f64::from(clamp(value)) / 2_000.0);
        Self((linear * f64::from(Q16_ONE)).round() as i32)
    }

    fn apply_i16(self, sample: i16) -> i16 {
        let product = i64::from(sample) * i64::from(self.0);
        let rounded = if product >= 0 {
            product + i64::from(Q16_ONE / 2)
        } else {
            product - i64::from(Q16_ONE / 2)
        };
        (rounded / i64::from(Q16_ONE)).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }

    fn apply_i8(self, sample: i8) -> i8 {
        let product = i64::from(sample) * i64::from(self.0);
        let rounded = if product >= 0 {
            product + i64::from(Q16_ONE / 2)
        } else {
            product - i64::from(Q16_ONE / 2)
        };
        (rounded / i64::from(Q16_ONE)).clamp(i64::from(i8::MIN), i64::from(i8::MAX)) as i8
    }

    fn scaled_percent(self, percent: u16) -> Self {
        let percent = percent.clamp(
            crate::MIN_HAPTICS_GAIN_PERCENT,
            crate::MAX_HAPTICS_GAIN_PERCENT,
        );
        Self(((i64::from(self.0) * i64::from(percent) + 50) / 100) as i32)
    }
}

/// Fixed-point form cached by the codec engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChannelGains {
    speaker_left: FixedGain,
    speaker_right: FixedGain,
    haptics_left: FixedGain,
    haptics_right: FixedGain,
    microphone: FixedGain,
}

impl From<AudioTrim> for ChannelGains {
    fn from(trim: AudioTrim) -> Self {
        Self::new(trim, crate::DEFAULT_HAPTICS_GAIN_PERCENT)
    }
}

impl ChannelGains {
    pub(crate) fn new(trim: AudioTrim, haptics_gain_percent: u16) -> Self {
        let trim = trim.clamped();
        Self {
            speaker_left: FixedGain::from_millibels(
                trim.speaker_mb.saturating_add(trim.speaker_left_mb),
            ),
            speaker_right: FixedGain::from_millibels(
                trim.speaker_mb.saturating_add(trim.speaker_right_mb),
            ),
            haptics_left: FixedGain::from_millibels(trim.haptics_left_mb)
                .scaled_percent(haptics_gain_percent),
            haptics_right: FixedGain::from_millibels(trim.haptics_right_mb)
                .scaled_percent(haptics_gain_percent),
            microphone: FixedGain::from_millibels(trim.microphone_mb),
        }
    }
}

impl Default for ChannelGains {
    fn default() -> Self {
        AudioTrim::UNITY.into()
    }
}

impl ChannelGains {
    pub(crate) fn speaker_left(self, sample: i16) -> i16 {
        self.speaker_left.apply_i16(sample)
    }

    pub(crate) fn speaker_right(self, sample: i16) -> i16 {
        self.speaker_right.apply_i16(sample)
    }

    pub(crate) fn haptics_left(self, sample: i16) -> i16 {
        self.haptics_left.apply_i16(sample)
    }

    pub(crate) fn haptics_right(self, sample: i16) -> i16 {
        self.haptics_right.apply_i16(sample)
    }

    pub(crate) fn microphone(self, sample: i16) -> i16 {
        self.microphone.apply_i16(sample)
    }

    pub(crate) fn haptics_left_i8(self, sample: i8) -> i8 {
        self.haptics_left.apply_i8(sample)
    }

    pub(crate) fn haptics_right_i8(self, sample: i8) -> i8 {
        self.haptics_right.apply_i8(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_is_bit_exact_for_every_sample_value() {
        let gain = FixedGain::from_millibels(0);
        for sample in i16::MIN..=i16::MAX {
            assert_eq!(gain.apply_i16(sample), sample);
        }
    }

    #[test]
    fn positive_gain_saturates_instead_of_wrapping() {
        let gain = FixedGain::from_millibels(MAX_TRIM_MILLIBELS);
        assert_eq!(gain.apply_i16(20_000), i16::MAX);
        assert_eq!(gain.apply_i16(-20_000), i16::MIN);
        assert_eq!(gain.apply_i8(100), i8::MAX);
        assert_eq!(gain.apply_i8(-100), i8::MIN);
    }

    #[test]
    fn trims_are_independent_and_clamped() {
        let gains: ChannelGains = AudioTrim {
            speaker_mb: 0,
            speaker_left_mb: MAX_TRIM_MILLIBELS + 1,
            speaker_right_mb: MIN_TRIM_MILLIBELS - 1,
            haptics_left_mb: 0,
            haptics_right_mb: 0,
            microphone_mb: 0,
        }
        .into();
        assert!(gains.speaker_left(1_000) > 1_000);
        assert!(gains.speaker_right(1_000) < 1_000);
        assert_eq!(gains.haptics_left(1_000), 1_000);
        assert_eq!(gains.microphone(-1_000), -1_000);
    }

    #[test]
    fn speaker_master_gain_is_applied_to_both_channels() {
        let gains: ChannelGains = AudioTrim {
            speaker_mb: -600,
            ..AudioTrim::UNITY
        }
        .into();
        assert!((499..=502).contains(&gains.speaker_left(1_000)));
        assert!((499..=502).contains(&gains.speaker_right(1_000)));
        assert_eq!(gains.haptics_left(1_000), 1_000);
        assert_eq!(gains.microphone(1_000), 1_000);
    }

    #[test]
    fn signed_haptics_intensity_scales_only_the_actuator_pair() {
        let stronger = ChannelGains::new(AudioTrim::UNITY, 150);
        let weaker = ChannelGains::new(AudioTrim::UNITY, 50);
        assert_eq!(stronger.haptics_left(1_000), 1_500);
        assert_eq!(stronger.haptics_right(-1_000), -1_500);
        assert_eq!(weaker.haptics_left(1_000), 500);
        assert_eq!(weaker.haptics_right(-1_000), -500);
        assert_eq!(stronger.speaker_left(1_000), weaker.speaker_left(1_000));
        assert_eq!(stronger.speaker_right(-1_000), weaker.speaker_right(-1_000));
        assert_eq!(stronger.microphone(1_000), weaker.microphone(1_000));
    }
}
