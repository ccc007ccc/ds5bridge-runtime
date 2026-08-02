//! DualSense report translation between the Bluetooth and wired formats.
//!
//! Every function here is a total function over byte slices. Nothing allocates,
//! nothing performs I/O, and nothing keeps state that outlives a call. That is
//! what lets the hot path call into this module without thinking about cost,
//! and what lets the whole protocol be tested against recorded captures with no
//! controller present.
//!
//! Measured native USB/Bluetooth captures and controller qualification vectors
//! are the source of truth. Community firmware is useful only as corroboration
//! for private fields that have also been verified against real hardware.

pub mod crc;

use thiserror::Error;

/// Bluetooth extended input report: 2-byte header, 63-byte payload, then the
/// remainder of the 78-byte frame.
pub const BT_INPUT_REPORT_ID: u8 = 0x31;
pub const BT_INPUT_REPORT_LEN: usize = 78;
/// Some stacks prefix the HIDP transaction byte; the firmware accepts both.
pub const BT_HIDP_INPUT_PREFIX: u8 = 0xA1;

/// Wired input report: 1-byte id then the same 63-byte payload.
pub const WIRED_INPUT_REPORT_ID: u8 = 0x01;
pub const WIRED_INPUT_REPORT_LEN: usize = 64;

/// The payload both transports carry, unchanged.
pub const INPUT_PAYLOAD_LEN: usize = 63;

/// Private identity used by the BlueZ-side UHID transport.
///
/// This is deliberately neither Bluetooth nor USB and deliberately does not
/// use Sony's VID/PID.  The UHID node is an implementation detail consumed by
/// the runtime; only the VHCI composite is allowed to identify as a native
/// DualSense to applications.
pub const INTERNAL_HID_BUS: u16 = 0x06; // BUS_VIRTUAL
pub const INTERNAL_HID_VENDOR: u16 = 0x4453; // "DS"
pub const INTERNAL_HID_PRODUCT: u16 = 0x3542; // "5B"
pub const INTERNAL_HID_VERSION: u16 = 0x0001;
pub const INTERNAL_HID_NAME: &str = "DS5Bridge Internal Transport";

/// Raw-only report descriptor for the private UHID transport.
///
/// The vendor-defined application keeps Linux from registering evdev, joydev,
/// touchpad, battery, LED or other controller-facing children for this
/// internal source.  It still declares the exact wired input, output and
/// Feature report sizes needed by hidraw and the runtime.  The public VHCI
/// composite continues to use the captured native DualSense descriptor.
pub const INTERNAL_HID_REPORT_DESCRIPTOR: [u8; 207] = [
    0x06, 0x00, 0xff, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x01, 0x09, 0x01, 0x15, 0x00, 0x26, 0xff, 0x00,
    0x75, 0x08, 0x95, 0x3f, 0x81, 0x02, 0x85, 0x02, 0x09, 0x02, 0x95, 0x2f, 0x91, 0x02, 0x85, 0x05,
    0x09, 0x05, 0x95, 0x28, 0xb1, 0x02, 0x85, 0x08, 0x09, 0x08, 0x95, 0x2f, 0xb1, 0x02, 0x85, 0x09,
    0x09, 0x09, 0x95, 0x13, 0xb1, 0x02, 0x85, 0x0a, 0x09, 0x0a, 0x95, 0x1a, 0xb1, 0x02, 0x85, 0x0b,
    0x09, 0x0b, 0x95, 0x29, 0xb1, 0x02, 0x85, 0x0c, 0x09, 0x0c, 0x95, 0x29, 0xb1, 0x02, 0x85, 0x20,
    0x09, 0x20, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x21, 0x09, 0x21, 0x95, 0x04, 0xb1, 0x02, 0x85, 0x22,
    0x09, 0x22, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x80, 0x09, 0x80, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x81,
    0x09, 0x81, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x82, 0x09, 0x82, 0x95, 0x09, 0xb1, 0x02, 0x85, 0x83,
    0x09, 0x83, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x84, 0x09, 0x84, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0x85,
    0x09, 0x85, 0x95, 0x02, 0xb1, 0x02, 0x85, 0xa0, 0x09, 0xa0, 0x95, 0x01, 0xb1, 0x02, 0x85, 0xe0,
    0x09, 0xe0, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0xf0, 0x09, 0xf0, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0xf1,
    0x09, 0xf1, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0xf2, 0x09, 0xf2, 0x95, 0x0f, 0xb1, 0x02, 0x85, 0xf4,
    0x09, 0xf4, 0x95, 0x3f, 0xb1, 0x02, 0x85, 0xf5, 0x09, 0xf5, 0x95, 0x03, 0xb1, 0x02, 0xc0,
];

/// Bit 1 of the Bluetooth sequence byte marks a report carrying microphone
/// audio instead of controller state.
const MIC_AUDIO_FLAG: u8 = 0x02;

/// A microphone frame is a single 10 ms stereo CELT frame.
///
/// Observed on a live link, every frame carries TOC `0xD4`: config 26 —
/// CELT-only, superwideband — with the stereo bit set and one frame per
/// packet. The controller has a two-microphone array. Consumers may still
/// decode it to mono; `opus_decode` downmixes, and that is what the audio
/// crate does.
pub const MIC_OPUS_FRAME_LEN: usize = 71;

/// Give each controller its own microphone side channel.
///
/// The UHID `uniq` field is the controller MAC. Requiring exactly that format
/// keeps the resulting path inside the downstream-provided runtime directory
/// and prevents two Bluetooth DualSense controllers from mixing frames.
pub fn microphone_socket_name(uniq: &str) -> Option<String> {
    let mut octets = [0u8; 6];
    let mut parts = uniq.trim().split(':');
    for octet in &mut octets {
        let part = parts.next()?;
        if part.len() != 2 {
            return None;
        }
        *octet = u8::from_str_radix(part, 16).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(format!(
        "mic-{:02x}_{:02x}_{:02x}_{:02x}_{:02x}_{:02x}.sock",
        octets[0], octets[1], octets[2], octets[3], octets[4], octets[5]
    ))
}

pub fn microphone_socket_path(
    runtime_dir: &std::path::Path,
    uniq: &str,
) -> Option<std::path::PathBuf> {
    Some(runtime_dir.join(microphone_socket_name(uniq)?))
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("report is {len} bytes, need at least {need}")]
    TooShort { len: usize, need: usize },
    #[error("unrecognised report id 0x{0:02X}")]
    UnknownReport(u8),
    #[error("payload is {len} bytes, need {need}")]
    ShortPayload { len: usize, need: usize },
}

/// What a Bluetooth input report turned out to contain.
///
/// The microphone payload borrows from the caller's read buffer rather than
/// being copied, so the audio module decides whether a copy is warranted.
#[derive(Debug, PartialEq, Eq)]
pub enum BluetoothInput<'a> {
    /// Controller state, ready to be republished as a wired report.
    State {
        sequence: u8,
        payload: &'a [u8; INPUT_PAYLOAD_LEN],
    },
    /// An Opus frame from the controller's microphone.
    MicAudio { sequence: u8, opus: &'a [u8] },
}

/// Extract the microphone Opus frame from a `MicAudio` payload.
///
/// The audio-flagged report carries one more sub-header byte after the
/// sequence, and only then the fixed 71-byte frame. The firmware's parser
/// skips exactly one byte (`payload_offset + 1`) before handing the frame to
/// its decoder, and that offset was verified against real captures; getting
/// it wrong does not fail loudly, it just makes every frame undecodable.
pub fn mic_frame(payload: &[u8]) -> Option<&[u8; MIC_OPUS_FRAME_LEN]> {
    payload
        .get(1..1 + MIC_OPUS_FRAME_LEN)
        .and_then(|slice| slice.try_into().ok())
}

/// Split a Bluetooth input report into its header and payload.
///
/// Accepts both the bare `0x31` framing and the `0xA1`-prefixed HIDP framing,
/// because different stacks deliver different ones and the firmware handles
/// both. Returns `Err` rather than panicking on anything malformed: a
/// controller on a marginal link does deliver truncated reports, and a panic
/// there would take down the bridge.
pub fn parse_bluetooth(bytes: &[u8]) -> Result<BluetoothInput<'_>, ParseError> {
    let (sequence, payload) = match bytes {
        [BT_HIDP_INPUT_PREFIX, BT_INPUT_REPORT_ID, sequence, rest @ ..] => (*sequence, rest),
        [BT_INPUT_REPORT_ID, sequence, rest @ ..] => (*sequence, rest),
        [] => return Err(ParseError::TooShort { len: 0, need: 2 }),
        [id, ..] => return Err(ParseError::UnknownReport(*id)),
    };

    if sequence & MIC_AUDIO_FLAG != 0 {
        return Ok(BluetoothInput::MicAudio {
            sequence,
            opus: payload,
        });
    }

    let payload: &[u8; INPUT_PAYLOAD_LEN] = payload
        .get(..INPUT_PAYLOAD_LEN)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(ParseError::ShortPayload {
            len: payload.len(),
            need: INPUT_PAYLOAD_LEN,
        })?;

    Ok(BluetoothInput::State { sequence, payload })
}

/// Rewrite a Bluetooth state payload as the wired report the virtual device
/// publishes.
///
/// The payload is identical between transports; only the header differs. The
/// firmware forwards it unchanged for exactly this reason.
pub fn write_wired(payload: &[u8; INPUT_PAYLOAD_LEN], out: &mut [u8; WIRED_INPUT_REPORT_LEN]) {
    out[0] = WIRED_INPUT_REPORT_ID;
    out[1..].copy_from_slice(payload);
}

/// Bluetooth output reports the host sends to the controller.
pub mod output {
    use super::crc;

    pub const SET_STATE_ID: u8 = 0x31;
    pub const SET_STATE_LEN: usize = 78;

    pub const AUDIO_STATUS_ID: u8 = 0x32;
    pub const AUDIO_STATUS_LEN: usize = 142;

    /// `0x36` — the single-frame audio report, which this project does not
    /// send.
    ///
    /// It is kept as a named id because the layout is documented in
    /// `docs/PROTOCOL.md` and a capture may contain one, but there is
    /// no builder: `0x39` carries twice the audio for the same three baseband
    /// slots, and the firmware's own `0x36` sender is marked `unused` with no
    /// call sites. It was retained here for a while as "an MTU fallback",
    /// except nothing ever selected it — 552 bytes fits inside L2CAP's
    /// default 672 — which made it a dead abstraction rather than a fallback.
    pub const AUDIO_ID: u8 = 0x36;

    /// The realtime audio report: two 10 ms frames and two haptics blocks in
    /// one packet.
    ///
    /// This is what the firmware actually shipped — its 0x36 path is dead
    /// code with no call sites. The reason is airtime. BR/EDR quantises every
    /// packet to 1, 3 or 5 baseband slots, and a 0x36 (403 bytes on the ACL
    /// wire) and a 0x39 (552 bytes) both round up to the same 3-slot packet.
    /// So 0x39 carries twice the audio for the same slots: 50 packets a
    /// second instead of 100, halving the airtime stolen from the
    /// controller's input reports.
    ///
    /// 552 is exactly the 3-DH3 payload limit, with no margin. One extra byte
    /// anywhere spills into a 5-slot packet and most of the benefit is lost.
    pub const AUDIO_RT_ID: u8 = 0x39;
    pub const AUDIO_RT_LEN: usize = 547;

    /// A block that can appear in a composite output report.
    ///
    /// After `[report id][sequence]` an output report's body is a sequence of
    /// tagged blocks, and the tag is *generated* rather than chosen: it is the
    /// block's base id with the multiplicity ORed in. Every tag byte in the
    /// protocol — 0x90, 0x91, 0x92, 0x93, 0x96, 0xD2, 0xD3, 0xD6 — falls out
    /// of this one rule.
    ///
    /// Writing tag bytes as literals is how this gets broken. An earlier
    /// version wrote a bare `0x13` for the speaker block, and no CRC test
    /// could catch it: the report was perfectly well-formed and the
    /// controller simply did not recognise the block, so nothing happened and
    /// nothing said why.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    pub enum Block {
        SetState = 0x10,
        AudioHeader = 0x11,
        Haptics = 0x12,
        /// Opus destined for the controller's built-in speaker.
        Speaker = 0x13,
        /// Opus destined for the 3.5 mm headset jack.
        Headset = 0x16,
    }

    /// How many instances of a block follow its tag.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    pub enum Count {
        One = 0x80,
        Two = 0xC0,
    }

    impl Block {
        /// The byte that introduces this block on the wire.
        ///
        /// The *length* byte after a doubled tag is still the per-block
        /// length: a doubled haptics block declares 64 while 128 bytes
        /// follow. The `Two` bit is what says "twice".
        pub const fn tag(self, count: Count) -> u8 {
            self as u8 | count as u8
        }

        /// Where a speaker frame should play, from the headset jack.
        pub const fn speaker_for(headset: bool) -> Self {
            if headset {
                Block::Headset
            } else {
                Block::Speaker
            }
        }
    }

    /// Payload the set-state block carries, shared by every output report.
    pub const SET_STATE_BLOCK_LEN: usize = 63;
    pub const HAPTICS_BLOCK_LEN: usize = 64;
    pub const SPEAKER_OPUS_LEN: usize = 200;

    pub const MAX_SPEAKER_HARDWARE_GAIN: u8 = 7;
    pub const MIN_FEEDBACK_INTENSITY_ADJUSTMENT: i8 = -100;
    pub const MAX_FEEDBACK_INTENSITY_ADJUSTMENT: i8 = 100;
    pub const FEEDBACK_INTENSITY_ADJUSTMENT_STEP: i8 = 5;

    /// Controller microphone routing encoded in `AudioControl.MicSelect`.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    #[repr(u8)]
    pub enum MicrophoneSource {
        #[default]
        Auto = 0,
        BuiltIn = 1,
        Headset = 2,
        Off = 3,
    }

    impl MicrophoneSource {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Auto => "auto",
                Self::BuiltIn => "builtin",
                Self::Headset => "headset",
                Self::Off => "off",
            }
        }

        pub const fn code(self) -> u8 {
            self as u8
        }

        pub const fn from_code(code: u8) -> Option<Self> {
            match code {
                0 => Some(Self::Auto),
                1 => Some(Self::BuiltIn),
                2 => Some(Self::Headset),
                3 => Some(Self::Off),
                _ => None,
            }
        }
    }

    impl std::str::FromStr for MicrophoneSource {
        type Err = ();

        fn from_str(value: &str) -> Result<Self, Self::Err> {
            match value {
                "auto" => Ok(Self::Auto),
                "builtin" => Ok(Self::BuiltIn),
                "headset" => Ok(Self::Headset),
                "off" => Ok(Self::Off),
                _ => Err(()),
            }
        }
    }

    /// Overrides applied to a copy of the game-owned state immediately before
    /// transmission. Zero adjustment leaves the game-owned feedback unchanged.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct ControllerTuning {
        pub speaker_hardware_gain: u8,
        pub rumble_intensity_adjustment: i8,
        pub trigger_intensity_adjustment: i8,
        pub microphone_source: MicrophoneSource,
    }

    impl ControllerTuning {
        pub fn clamped(self) -> Self {
            Self {
                speaker_hardware_gain: self.speaker_hardware_gain.min(MAX_SPEAKER_HARDWARE_GAIN),
                rumble_intensity_adjustment: self.rumble_intensity_adjustment.clamp(
                    MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
                    MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
                ),
                trigger_intensity_adjustment: self.trigger_intensity_adjustment.clamp(
                    MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
                    MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
                ),
                microphone_source: self.microphone_source,
            }
        }
    }

    /// The state block every output report starts from, byte for byte the
    /// firmware's template (`s_ds5_set_state_default`). Flags claim every
    /// section valid, volumes are at 100, and the audio-control bytes carry the
    /// values the controller was observed to accept. Reports always send the
    /// full merged state; the controller applies what the flags allow.
    pub const DEFAULT_SET_STATE: [u8; SET_STATE_BLOCK_LEN] = [
        0xFD, 0xF7, 0x00, 0x00, 0x64, 0x64, 0xFF, 0x09, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x00, 0x00, 0x02, 0x01, 0x00, 0xFF,
        0xD7, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00,
    ];

    /// The shortest wired output payload worth merging: everything up to and
    /// including the lightbar colour. The kernel driver sends 62 bytes.
    pub const WIRED_OUTPUT_MIN_LEN: usize = 47;

    // Offsets within the state block, shared with the wired payload.
    pub const FLAGS0: usize = 0;
    const FLAGS1: usize = 1;
    pub const RUMBLE_RIGHT: usize = 2;
    pub const RUMBLE_LEFT: usize = 3;
    const VOLUME_HEADPHONES: usize = 4;
    const VOLUME_SPEAKER: usize = 5;
    const VOLUME_MIC: usize = 6;
    const AUDIO_CONTROL: usize = 7;
    /// The controller's own mute state, which this project deliberately
    /// never merges from the driver; see `merge_wired_output`.
    pub const MUTE_LIGHT: usize = 8;
    pub const AUDIO_MUTE: usize = 9;
    const RIGHT_TRIGGER_FFB: usize = 10;
    const LEFT_TRIGGER_FFB: usize = 21;
    const MOTOR_POWER_LEVEL: usize = 36;
    const AUDIO_CONTROL2: usize = 37;
    const FLAGS2: usize = 38;
    const HAPTIC_LOW_PASS: usize = 39;
    const LIGHT_FADE: usize = 41;
    const LIGHT_BRIGHTNESS: usize = 42;
    const PLAYER_LIGHTS: usize = 43;
    const LED_RED: usize = 44;

    // flags0 bits.
    pub const ENABLE_RUMBLE_EMULATION: u8 = 0x01;
    pub const USE_RUMBLE_NOT_HAPTICS: u8 = 0x02;
    const ALLOW_RIGHT_TRIGGER_FFB: u8 = 0x04;
    const ALLOW_LEFT_TRIGGER_FFB: u8 = 0x08;
    const ALLOW_HEADPHONE_VOLUME: u8 = 0x10;
    const ALLOW_SPEAKER_VOLUME: u8 = 0x20;
    const ALLOW_MIC_VOLUME: u8 = 0x40;
    const ALLOW_AUDIO_CONTROL: u8 = 0x80;
    // flags1 bits.
    /// Honoured by the controller, deliberately not honoured by us.
    #[allow(dead_code)]
    const ALLOW_MUTE_LIGHT: u8 = 0x01;
    #[allow(dead_code)]
    const ALLOW_AUDIO_MUTE: u8 = 0x02;
    const ALLOW_LED_COLOR: u8 = 0x04;
    const ALLOW_PLAYER_INDICATORS: u8 = 0x10;
    const ALLOW_HAPTIC_LOW_PASS: u8 = 0x20;
    const ALLOW_MOTOR_POWER_LEVEL: u8 = 0x40;
    const ALLOW_AUDIO_CONTROL2: u8 = 0x80;
    // flags2 bits.
    const ALLOW_LIGHT_BRIGHTNESS: u8 = 0x01;
    const ALLOW_LIGHT_FADE: u8 = 0x02;
    const ENABLE_IMPROVED_RUMBLE: u8 = 0x04;
    const USE_RUMBLE_NOT_HAPTICS2: u8 = 0x08;

    /// Apply bridge-owned hardware policy without mutating the persistent
    /// game state. This is called on a copy immediately before `0x31` is built,
    /// so returning a setting to automatic reveals the latest game value.
    pub fn apply_controller_tuning(
        state: &mut [u8; SET_STATE_BLOCK_LEN],
        tuning: ControllerTuning,
    ) {
        let tuning = tuning.clamped();

        if tuning.speaker_hardware_gain != 0 {
            state[FLAGS1] |= ALLOW_AUDIO_CONTROL2;
            state[AUDIO_CONTROL2] = (state[AUDIO_CONTROL2] & !0x07) | tuning.speaker_hardware_gain;
        }
        if tuning.rumble_intensity_adjustment != 0 {
            state[RUMBLE_RIGHT] = scale_u8(state[RUMBLE_RIGHT], tuning.rumble_intensity_adjustment);
            state[RUMBLE_LEFT] = scale_u8(state[RUMBLE_LEFT], tuning.rumble_intensity_adjustment);
        }
        if tuning.trigger_intensity_adjustment != 0 {
            scale_trigger_effect(
                &mut state[RIGHT_TRIGGER_FFB..RIGHT_TRIGGER_FFB + 11],
                tuning.trigger_intensity_adjustment,
            );
            scale_trigger_effect(
                &mut state[LEFT_TRIGGER_FFB..LEFT_TRIGGER_FFB + 11],
                tuning.trigger_intensity_adjustment,
            );
        }

        if tuning.microphone_source != MicrophoneSource::Auto {
            state[FLAGS0] |= ALLOW_AUDIO_CONTROL;
            state[AUDIO_CONTROL] = (state[AUDIO_CONTROL] & !0x03) | tuning.microphone_source as u8;
        }
    }

    fn scale_u8(value: u8, adjustment: i8) -> u8 {
        let factor = i32::from(100 + i16::from(adjustment));
        ((i32::from(value) * factor + 50) / 100).clamp(0, i32::from(u8::MAX)) as u8
    }

    /// Scale only the documented strength fields of official DualSense modes.
    /// Unknown, legacy, malformed and vendor-specific effects remain byte-exact.
    fn scale_trigger_effect(effect: &mut [u8], adjustment: i8) {
        const MODE_OFF: u8 = 0x05;
        const MODE_FEEDBACK: u8 = 0x21;
        const MODE_WEAPON: u8 = 0x25;
        const MODE_VIBRATION: u8 = 0x26;

        let Some((mode_byte, parameters)) = effect.split_first_mut() else {
            return;
        };
        let mode = *mode_byte;
        if parameters.len() != 10 {
            return;
        }

        match mode {
            MODE_FEEDBACK | MODE_VIBRATION => {
                let active = u16::from_le_bytes([parameters[0], parameters[1]]);
                let packed = u32::from_le_bytes([
                    parameters[2],
                    parameters[3],
                    parameters[4],
                    parameters[5],
                ]);
                let reserved_valid = active & !0x03ff == 0
                    && packed >> 30 == 0
                    && parameters[6] == 0
                    && parameters[7] == 0
                    && parameters[9] == 0
                    && (mode != MODE_FEEDBACK || parameters[8] == 0);
                if active == 0 || !reserved_valid {
                    return;
                }

                let mut next_active = 0u16;
                let mut next_packed = 0u32;
                for zone in 0..10 {
                    if active & (1 << zone) == 0 {
                        if (packed >> (zone * 3)) & 0x07 != 0 {
                            return;
                        }
                        continue;
                    }
                    let strength = ((packed >> (zone * 3)) & 0x07) as u8 + 1;
                    let scaled = scale_strength(strength, adjustment);
                    if scaled != 0 {
                        next_active |= 1 << zone;
                        next_packed |= u32::from(scaled - 1) << (zone * 3);
                    }
                }
                if next_active == 0 {
                    *mode_byte = MODE_OFF;
                    parameters.fill(0);
                    return;
                }
                parameters[0..2].copy_from_slice(&next_active.to_le_bytes());
                parameters[2..6].copy_from_slice(&next_packed.to_le_bytes());
            }
            MODE_WEAPON => {
                let active = u16::from_le_bytes([parameters[0], parameters[1]]);
                let canonical = if active == 0 {
                    false
                } else {
                    let start = active.trailing_zeros();
                    let end = 15 - active.leading_zeros();
                    active.count_ones() == 2
                        && (2..=7).contains(&start)
                        && end > start
                        && end <= 8
                        && parameters[2] <= 7
                        && parameters[3..].iter().all(|value| *value == 0)
                };
                if !canonical {
                    return;
                }
                let scaled = scale_strength(parameters[2] + 1, adjustment);
                if scaled == 0 {
                    *mode_byte = MODE_OFF;
                    parameters.fill(0);
                } else {
                    parameters[2] = scaled - 1;
                }
            }
            MODE_OFF => {}
            _ => {}
        }
    }

    fn scale_strength(value: u8, adjustment: i8) -> u8 {
        let factor = i32::from(100 + i16::from(adjustment));
        ((i32::from(value) * factor + 50) / 100).clamp(0, 8) as u8
    }

    /// Merge a wired output payload from the game into a persistent state
    /// block, honouring the payload's own valid flags.
    ///
    /// A direct port of the firmware's `apply_usb_set_state`, which is the
    /// verified translation between what `hid-playstation` writes over USB and
    /// what the controller accepts over Bluetooth. The merge is field-by-field
    /// rather than a copy because the wired payload only means the fields its
    /// flags mark valid: copying the rest would zero the volumes and audio
    /// routing that this side owns.
    ///
    /// `wired_payload` is the output report body after its `0x02` report id.
    /// Returns false (and changes nothing) for a payload too short to carry
    /// the flagged sections.
    /// Merge a wired output report into the persistent state block.
    ///
    /// Returns whether the block actually changed — *not* whether a report
    /// arrived. The distinction is the whole point, and getting it wrong cost
    /// this project a long time.
    ///
    /// `hid-playstation` writes an output report for reasons of its own, at a
    /// rate it chooses. Several of those carry only fields we deliberately do
    /// not forward, so the merge is a no-op. Returning `true` for those made
    /// the transmitter mark the state dirty and send a `0x31` anyway: measured
    /// on the air with `btmon`, **53 set-state reports a second whose payload
    /// was identical to the one before it**, against the four a second we
    /// believed we were sending.
    ///
    /// Two costs, both of which were being blamed on other things. They take
    /// airtime from the audio stream on a link that is already contended. And
    /// they keep a loop closed: the driver writes because the controller's
    /// mute state changed, we relay a report, the controller reacts, and the
    /// mute indicator flickers for as long as it runs.
    pub fn merge_wired_output(state: &mut [u8; SET_STATE_BLOCK_LEN], wired_payload: &[u8]) -> bool {
        if wired_payload.len() < WIRED_OUTPUT_MIN_LEN {
            return false;
        }
        let before = *state;
        let flags0 = wired_payload[FLAGS0];
        let flags1 = wired_payload[FLAGS1];
        let flags2 = wired_payload[FLAGS2];

        // Rumble-mode bits pass through unconditionally: the driver decides
        // whether classic rumble or haptics emulation is in force.
        let rumble_bits = ENABLE_RUMBLE_EMULATION | USE_RUMBLE_NOT_HAPTICS;
        state[FLAGS0] = (state[FLAGS0] & !rumble_bits) | (flags0 & rumble_bits);
        let rumble2_bits = ENABLE_IMPROVED_RUMBLE | USE_RUMBLE_NOT_HAPTICS2;
        state[FLAGS2] = (state[FLAGS2] & !rumble2_bits) | (flags2 & rumble2_bits);

        if state[FLAGS0] & USE_RUMBLE_NOT_HAPTICS != 0
            || state[FLAGS2] & USE_RUMBLE_NOT_HAPTICS2 != 0
        {
            state[RUMBLE_RIGHT] = wired_payload[RUMBLE_RIGHT];
            state[RUMBLE_LEFT] = wired_payload[RUMBLE_LEFT];
        } else {
            // No rumble mode selected means the motors must be off, not
            // left at whatever the last report set them to.
            state[RUMBLE_RIGHT] = 0;
            state[RUMBLE_LEFT] = 0;
        }

        if flags0 & ALLOW_HEADPHONE_VOLUME != 0 {
            state[VOLUME_HEADPHONES] = wired_payload[VOLUME_HEADPHONES];
        }
        if flags0 & ALLOW_SPEAKER_VOLUME != 0 {
            state[VOLUME_SPEAKER] = wired_payload[VOLUME_SPEAKER];
        }
        if flags0 & ALLOW_MIC_VOLUME != 0 {
            state[VOLUME_MIC] = wired_payload[VOLUME_MIC];
        }
        if flags0 & ALLOW_AUDIO_CONTROL != 0 {
            state[AUDIO_CONTROL] = wired_payload[AUDIO_CONTROL];
        }
        // Mute is deliberately NOT forwarded, and this is the one place in the
        // merge where we refuse the driver.
        //
        // The controller owns its own mute state: it has the button, it keeps
        // the state, and it reports it back in payload byte 53 bit 2 — which
        // is exactly what its indicator shows. `hid-playstation`, bound to our
        // *virtual* device, believes it owns that state too: it has
        // `update_mic_mute`, and it writes the mute light and audio-mute
        // fields whenever its own notion changes.
        //
        // Forwarding those writes closes a loop. The controller's state
        // reaches the driver as input, the driver's answer reaches the
        // controller as output, and the controller's state changes again. Two
        // owners of one piece of state, and the observable result is the mute
        // indicator flickering for as long as the microphone is open — which
        // is precisely the symptom this project chased through three wrong
        // explanations.
        //
        // Dropping the two fields breaks the loop at the only point where it
        // can be broken without inventing a mute state of our own. The button
        // still works: it is handled entirely inside the controller. What is
        // lost is a game's ability to drive the mute indicator remotely, which
        // no game does, and which is not worth a blinking light.
        if flags0 & ALLOW_RIGHT_TRIGGER_FFB != 0 {
            state[RIGHT_TRIGGER_FFB..RIGHT_TRIGGER_FFB + 11]
                .copy_from_slice(&wired_payload[RIGHT_TRIGGER_FFB..RIGHT_TRIGGER_FFB + 11]);
        }
        if flags0 & ALLOW_LEFT_TRIGGER_FFB != 0 {
            state[LEFT_TRIGGER_FFB..LEFT_TRIGGER_FFB + 11]
                .copy_from_slice(&wired_payload[LEFT_TRIGGER_FFB..LEFT_TRIGGER_FFB + 11]);
        }
        if flags1 & ALLOW_MOTOR_POWER_LEVEL != 0 {
            state[MOTOR_POWER_LEVEL] = wired_payload[MOTOR_POWER_LEVEL];
        }
        if flags1 & ALLOW_AUDIO_CONTROL2 != 0 {
            state[AUDIO_CONTROL2] = wired_payload[AUDIO_CONTROL2];
        }
        if flags1 & ALLOW_HAPTIC_LOW_PASS != 0 {
            state[HAPTIC_LOW_PASS] = wired_payload[HAPTIC_LOW_PASS];
        }
        if flags2 & ALLOW_LIGHT_FADE != 0 {
            state[LIGHT_FADE] = wired_payload[LIGHT_FADE];
        }
        if flags2 & ALLOW_LIGHT_BRIGHTNESS != 0 {
            state[LIGHT_BRIGHTNESS] = wired_payload[LIGHT_BRIGHTNESS];
        }
        if flags1 & ALLOW_PLAYER_INDICATORS != 0 {
            state[PLAYER_LIGHTS] = wired_payload[PLAYER_LIGHTS];
        }
        if flags1 & ALLOW_LED_COLOR != 0 && wired_payload.len() >= LED_RED + 3 {
            state[LED_RED..LED_RED + 3].copy_from_slice(&wired_payload[LED_RED..LED_RED + 3]);
        }
        *state != before
    }

    /// The audio buffer length the controller is told to keep, repeated in
    /// every audio report.
    ///
    /// 48, because that is what the firmware ships
    /// (`M61_WEB_AUDIO_BUFFER_LENGTH_DEFAULT`), and an earlier version here
    /// mistook a builder's zero-fallback for the value.
    ///
    /// Worth being exact about, because the fallbacks disagree with each
    /// other: the `0x36` and `0x32` builders substitute **64** for a caller
    /// that passes zero (`dualsense_output.c:335`, `:461`), while the `0x39`
    /// builder — the only one this project uses — substitutes **48**
    /// (`:400`). Reading the wrong one is how 64 got here.
    pub const AUDIO_BUFFER_LEN: u8 = 48;

    /// Only the low nibble of the sequence is used, in the high nibble of the
    /// header byte. The controller uses it to detect loss.
    fn header(sequence: u8) -> u8 {
        (sequence & 0x0F) << 4
    }

    /// Build a set-state report: rumble, lights and trigger effects.
    pub fn build_set_state(
        state: &[u8; SET_STATE_BLOCK_LEN],
        sequence: u8,
        out: &mut [u8; SET_STATE_LEN],
    ) {
        out.fill(0);
        out[0] = SET_STATE_ID;
        out[1] = header(sequence);
        // The one place a base id appears untagged: 0x31's body is the
        // block itself with no length byte, so there is no multiplicity to
        // announce. The firmware writes a bare 0x10 here.
        out[2] = Block::SetState as u8;
        out[3..3 + SET_STATE_BLOCK_LEN].copy_from_slice(state);
        crc::seal(out);
    }

    /// Build the compact audio-status report used as the microphone handshake.
    ///
    /// This report changes controller audio state but carries no audio slot.
    /// In particular it has no audio packet counter: consuming one here makes
    /// the first two-frame `0x39` start at three instead of two, and current
    /// controller firmware silently rejects the stream.
    pub fn build_audio_status(mic_active: bool, sequence: u8, out: &mut [u8; AUDIO_STATUS_LEN]) {
        out.fill(0);
        out[0] = AUDIO_STATUS_ID;
        out[1] = header(sequence);
        out[2] = Block::AudioHeader.tag(Count::One);
        out[3] = 1;
        out[4] = if mic_active { 0x03 } else { 0x02 };
        crc::seal(out);
    }

    /// Build the realtime audio report: two frames of audio and haptics.
    ///
    /// Unlike `0x36`, this report has **no set-state block**. Lights, rumble
    /// and trigger effects cannot ride along and must be sent separately as a
    /// `0x31`; that is precisely why the firmware needed a transmit
    /// scheduler.
    ///
    /// Three details differ from `0x36` in ways nothing will report as an
    /// error — the controller simply ignores a malformed report:
    ///
    /// * byte 3 is 6, not 7, and the buffer length is repeated four times,
    ///   not five, so every offset after it shifts by one;
    /// * the declared block lengths at 11 and 141 are per-block (64 and 200)
    ///   even though twice that is copied — the `0x40`/`0x80` bit in each tag
    ///   is what announces the doubling;
    /// * the speaker block id is `| 0xC0`, not `| 0x80`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_audio_rt(
        haptics: [&[u8; HAPTICS_BLOCK_LEN]; 2],
        opus: [&[u8; SPEAKER_OPUS_LEN]; 2],
        headset: bool,
        mic_active: bool,
        buffer_len: u8,
        packet_counter: u8,
        sequence: u8,
        out: &mut [u8; AUDIO_RT_LEN],
    ) {
        out.fill(0);
        out[0] = AUDIO_RT_ID;
        out[1] = header(sequence);
        out[2] = Block::AudioHeader.tag(Count::One);
        out[3] = 6;
        out[4] = if mic_active { 0x7F } else { 0x7E };
        // The four bytes between the microphone flag and the packet counter.
        //
        // This project has always filled all four with one value, because the
        // firmware does — its web config has a single "audio buffer length"
        // knob and it writes that knob into every one of them. That made them
        // *look* like copies.
        //
        // SAxense, an independent implementation, writes `{0, 0, 0, 0, 0xFF}`
        // into the equivalent five bytes of a `0x32`. Not one value repeated:
        // zeros, then `0xFF` immediately before the counter. That fits an
        // observation this project could not otherwise explain — raising the
        // "buffer" helps monotonically all the way to 255, which is exactly
        // when the last of those bytes finally reaches `0xFF`.
        //
        // Both fillings are kept until an ear decides between them, because
        // nothing published documents these bytes and guessing is what got us
        // here.
        if buffer_len == u8::MAX && std::env::var_os("DS5_HEADER_SAXENSE").is_some() {
            out[5..8].fill(0);
            out[8] = 0xFF;
        } else {
            out[5..9].fill(if buffer_len == 0 {
                AUDIO_BUFFER_LEN
            } else {
                buffer_len
            });
        }
        out[9] = packet_counter;
        out[10] = Block::Haptics.tag(Count::Two);
        out[11] = HAPTICS_BLOCK_LEN as u8;
        out[12..12 + HAPTICS_BLOCK_LEN].copy_from_slice(haptics[0]);
        out[76..76 + HAPTICS_BLOCK_LEN].copy_from_slice(haptics[1]);
        out[140] = Block::speaker_for(headset).tag(Count::Two);
        out[141] = SPEAKER_OPUS_LEN as u8;
        out[142..142 + SPEAKER_OPUS_LEN].copy_from_slice(opus[0]);
        out[342..342 + SPEAKER_OPUS_LEN].copy_from_slice(opus[1]);
        // out[542] stays zero: reserved padding the firmware never writes.
        crc::seal(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_hid_is_vendor_defined_and_carries_only_raw_contracts() {
        assert_eq!(INTERNAL_HID_BUS, 0x06);
        assert_ne!(INTERNAL_HID_VENDOR, 0x054c);
        assert_ne!(INTERNAL_HID_PRODUCT, 0x0ce6);
        assert_eq!(
            &INTERNAL_HID_REPORT_DESCRIPTOR[..7],
            &[0x06, 0x00, 0xff, 0x09, 0x01, 0xa1, 0x01],
            "the top-level application must stay on the vendor page so hid-input ignores it"
        );
        assert_eq!(
            &INTERNAL_HID_REPORT_DESCRIPTOR[7..22],
            &[
                0x85, 0x01, 0x09, 0x01, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x3f, 0x81,
                0x02,
            ],
            "wired input must remain report id plus 63 payload bytes"
        );
        assert_eq!(
            &INTERNAL_HID_REPORT_DESCRIPTOR[22..30],
            &[0x85, 0x02, 0x09, 0x02, 0x95, 0x2f, 0x91, 0x02],
            "wired output must remain report id plus 47 payload bytes"
        );

        let declared: Vec<_> = INTERNAL_HID_REPORT_DESCRIPTOR[30..206]
            .chunks_exact(8)
            .map(|item| {
                assert_eq!(item[0], 0x85);
                assert_eq!(item[2], 0x09);
                assert_eq!(item[1], item[3]);
                assert_eq!(item[4], 0x95);
                assert_eq!(&item[6..], &[0xb1, 0x02]);
                (item[1], usize::from(item[5]) + 1)
            })
            .collect();
        assert_eq!(declared, crate::usb::NATIVE_FEATURE_REPORTS);
        assert_eq!(INTERNAL_HID_REPORT_DESCRIPTOR[206], 0xc0);
    }

    fn bt_state_report(sequence: u8) -> [u8; BT_INPUT_REPORT_LEN] {
        let mut report = [0u8; BT_INPUT_REPORT_LEN];
        report[0] = BT_INPUT_REPORT_ID;
        report[1] = sequence;
        for (index, byte) in report[2..2 + INPUT_PAYLOAD_LEN].iter_mut().enumerate() {
            *byte = index as u8;
        }
        report
    }

    #[test]
    fn parses_a_state_report() {
        let report = bt_state_report(0xD1);
        match parse_bluetooth(&report).unwrap() {
            BluetoothInput::State { sequence, payload } => {
                assert_eq!(sequence, 0xD1);
                assert_eq!(payload[0], 0);
                assert_eq!(payload[62], 62);
            }
            other => panic!("expected state, got {other:?}"),
        }
    }

    #[test]
    fn recognises_the_microphone_flag() {
        // 0xD3 has bit 1 set; 0xD1 does not. Only the flag decides.
        let report = bt_state_report(0xD3);
        assert!(matches!(
            parse_bluetooth(&report).unwrap(),
            BluetoothInput::MicAudio { sequence: 0xD3, .. }
        ));
    }

    #[test]
    fn accepts_the_hidp_prefixed_framing() {
        let bare = bt_state_report(0x10);
        let mut prefixed = [0u8; BT_INPUT_REPORT_LEN + 1];
        prefixed[0] = BT_HIDP_INPUT_PREFIX;
        prefixed[1..].copy_from_slice(&bare);
        assert_eq!(
            parse_bluetooth(&prefixed).unwrap(),
            parse_bluetooth(&bare).unwrap()
        );
    }

    #[test]
    fn wired_translation_preserves_the_payload() {
        let report = bt_state_report(0x40);
        let BluetoothInput::State { payload, .. } = parse_bluetooth(&report).unwrap() else {
            panic!("expected state");
        };
        let mut wired = [0u8; WIRED_INPUT_REPORT_LEN];
        write_wired(payload, &mut wired);
        assert_eq!(wired[0], WIRED_INPUT_REPORT_ID);
        assert_eq!(&wired[1..], &report[2..2 + INPUT_PAYLOAD_LEN]);
    }

    #[test]
    fn rejects_rather_than_panics_on_junk() {
        assert!(parse_bluetooth(&[]).is_err());
        assert!(parse_bluetooth(&[0x99]).is_err());
        // A truncated state report is the realistic failure on a bad link.
        assert!(parse_bluetooth(&[BT_INPUT_REPORT_ID, 0x00, 1, 2, 3]).is_err());
    }

    #[test]
    fn never_panics_on_arbitrary_input() {
        // Cheap stand-in for a fuzzer: every length and every leading byte.
        let mut buffer = [0u8; 80];
        for (index, byte) in buffer.iter_mut().enumerate() {
            *byte = index as u8;
        }
        for first in 0u16..=255 {
            buffer[0] = first as u8;
            for len in 0..buffer.len() {
                let _ = parse_bluetooth(&buffer[..len]);
            }
        }
    }

    #[test]
    fn output_reports_carry_their_id_and_sequence() {
        let state = [0u8; output::SET_STATE_BLOCK_LEN];
        let mut out = [0u8; output::SET_STATE_LEN];
        output::build_set_state(&state, 0x0A, &mut out);
        assert_eq!(out[0], output::SET_STATE_ID);
        assert_eq!(out[1], 0xA0, "sequence goes in the high nibble");
        assert_eq!(out[2], output::Block::SetState as u8);
    }

    #[test]
    fn repeating_a_report_is_not_a_second_change() {
        // The driver writes output reports at a rate of its own choosing, and
        // many are byte-identical to the one before. Treating each arrival as a
        // change made the transmitter send an identical set-state report every
        // time: measured on the air with btmon at 53 a second, against the four
        // a second we believed we were sending. They take airtime from audio,
        // and they keep the mute feedback loop turning.
        let mut state = output::DEFAULT_SET_STATE;

        // The first report settles the block — the driver's flag bits differ
        // from our defaults, so this one genuinely changes it.
        let mut wired = vec![0u8; 63];
        wired[1] = 0x03; // allow mute light + audio mute, neither of which we merge
        assert!(output::merge_wired_output(&mut state, &wired));
        let settled = state;

        // Every identical repeat after that changes nothing and must say so.
        for _ in 0..5 {
            assert!(
                !output::merge_wired_output(&mut state, &wired),
                "an identical report must not mark the state dirty again"
            );
            assert_eq!(state, settled, "and must not alter the block");
        }

        // A report that really does differ is still reported as a change.
        let mut rumble = wired.clone();
        rumble[0] = 0x03; // rumble emulation + use rumble
        rumble[2] = 0x40;
        assert!(output::merge_wired_output(&mut state, &rumble));
        assert!(
            !output::merge_wired_output(&mut state, &rumble),
            "but only once"
        );
    }

    #[test]
    fn every_tag_byte_comes_from_the_rule() {
        use output::{Block, Count};
        // The whole point of the enum: these eight bytes are the complete set
        // of tags in the protocol, and none of them is written as a literal.
        assert_eq!(Block::SetState.tag(Count::One), 0x90);
        assert_eq!(Block::AudioHeader.tag(Count::One), 0x91);
        assert_eq!(Block::Haptics.tag(Count::One), 0x92);
        assert_eq!(Block::Speaker.tag(Count::One), 0x93);
        assert_eq!(Block::Headset.tag(Count::One), 0x96);
        assert_eq!(Block::Haptics.tag(Count::Two), 0xD2);
        assert_eq!(Block::Speaker.tag(Count::Two), 0xD3);
        assert_eq!(Block::Headset.tag(Count::Two), 0xD6);

        // The jack decides which of the two speaker blocks is meant.
        assert_eq!(Block::speaker_for(false), Block::Speaker);
        assert_eq!(Block::speaker_for(true), Block::Headset);
    }

    #[test]
    fn the_realtime_report_matches_the_firmware_byte_for_byte() {
        // Every one of these differs from 0x36 in a way that produces a
        // perfectly well-formed report the controller silently ignores.
        let haptics0 = [0x11u8; output::HAPTICS_BLOCK_LEN];
        let haptics1 = [0x22u8; output::HAPTICS_BLOCK_LEN];
        let opus0 = [0x33u8; output::SPEAKER_OPUS_LEN];
        let opus1 = [0x44u8; output::SPEAKER_OPUS_LEN];
        let mut out = [0u8; output::AUDIO_RT_LEN];
        output::build_audio_rt(
            [&haptics0, &haptics1],
            [&opus0, &opus1],
            false,
            true,
            0,
            9,
            2,
            &mut out,
        );

        assert_eq!(out.len(), 547);
        assert_eq!(out[0], 0x39);
        assert_eq!(out[1], 0x20, "sequence in the high nibble");
        assert_eq!(out[2], output::Block::AudioHeader.tag(output::Count::One));
        assert_eq!(out[3], 6, "0x36 uses 7 here; 0x39 declares one less");
        assert_eq!(out[4], 0x7F, "bit 7 is clear on 0x39, unlike 0xFF on 0x36");
        assert_eq!(
            &out[5..9],
            &[output::AUDIO_BUFFER_LEN; 4],
            "four copies, not five"
        );
        assert_eq!(out[9], 9, "packet counter, one byte earlier than in 0x36");
        assert_eq!(out[10], 0xD2, "haptics tag with the doubling bit");
        assert_eq!(out[11], 64, "per-block length even though 128 bytes follow");
        assert_eq!(out[12], 0x11);
        assert_eq!(out[76], 0x22, "second haptics block");
        assert_eq!(out[140], 0xD3, "speaker block id with 0xC0, not 0x80");
        assert_eq!(
            out[141], 200,
            "per-block length even though 400 bytes follow"
        );
        assert_eq!(out[142], 0x33);
        assert_eq!(out[342], 0x44, "second Opus frame");
        assert_eq!(out[542], 0, "reserved padding stays zero");
        assert!(crc::verify(&out));
    }

    #[test]
    fn compact_audio_status_does_not_claim_an_audio_slot() {
        let mut active = [0xFFu8; output::AUDIO_STATUS_LEN];
        output::build_audio_status(true, 3, &mut active);
        assert_eq!(active[0], 0x32);
        assert_eq!(active[1], 0x30);
        assert_eq!(active[2], 0x91);
        assert_eq!(active[3], 1);
        assert_eq!(active[4], 0x03);
        assert!(active[5..138].iter().all(|byte| *byte == 0));
        assert!(crc::verify(&active));

        let mut inactive = [0u8; output::AUDIO_STATUS_LEN];
        output::build_audio_status(false, 4, &mut inactive);
        assert_eq!(inactive[4], 0x02);
        assert!(crc::verify(&inactive));
    }

    #[test]
    fn the_realtime_report_routes_to_the_headset_the_same_way() {
        let haptics = [0u8; output::HAPTICS_BLOCK_LEN];
        let opus = [0u8; output::SPEAKER_OPUS_LEN];
        let mut out = [0u8; output::AUDIO_RT_LEN];
        output::build_audio_rt(
            [&haptics, &haptics],
            [&opus, &opus],
            true,
            false,
            0,
            0,
            0,
            &mut out,
        );
        assert_eq!(out[140], 0xD6);
        assert_eq!(out[4], 0x7E, "mic off");
    }

    #[test]
    fn a_realtime_report_fits_one_three_slot_bluetooth_packet() {
        // 547 + 1 HIDP transaction byte + 4 L2CAP header = 552, which is
        // exactly the 3-DH3 payload limit. One more byte costs five slots
        // instead of three and undoes the reason for using 0x39 at all.
        const HIDP_PREFIX: usize = 1;
        const L2CAP_HEADER: usize = 4;
        const THREE_DH3_PAYLOAD: usize = 552;
        assert_eq!(
            output::AUDIO_RT_LEN + HIDP_PREFIX + L2CAP_HEADER,
            THREE_DH3_PAYLOAD
        );
    }

    #[test]
    fn a_speaker_frame_with_the_mic_off_must_say_so() {
        // Byte 4 rides in every audio report, not only the 0x32 handshake; a
        // stream that hardcoded 0xFF would re-enable the microphone as a side
        // effect of playing sound.
        let haptics = [0u8; output::HAPTICS_BLOCK_LEN];
        let opus = [0u8; output::SPEAKER_OPUS_LEN];
        let mut out = [0u8; output::AUDIO_RT_LEN];
        output::build_audio_rt(
            [&haptics, &haptics],
            [&opus, &opus],
            false,
            false,
            0,
            0,
            0,
            &mut out,
        );
        assert_eq!(out[4], 0x7E, "0x39 spelling of the microphone being off");
    }

    #[test]
    fn headset_routing_changes_only_the_block_id() {
        let haptics = [0u8; output::HAPTICS_BLOCK_LEN];
        let opus = [0u8; output::SPEAKER_OPUS_LEN];
        let mut speaker = [0u8; output::AUDIO_RT_LEN];
        let mut headset = [0u8; output::AUDIO_RT_LEN];
        let build = |jack, out: &mut [u8; output::AUDIO_RT_LEN]| {
            output::build_audio_rt(
                [&haptics, &haptics],
                [&opus, &opus],
                jack,
                true,
                0,
                0,
                0,
                out,
            )
        };
        build(false, &mut speaker);
        build(true, &mut headset);

        // The doubled forms: 0x13 and 0x16 with the two-instance bits.
        assert_eq!(speaker[140], 0xD3);
        assert_eq!(headset[140], 0xD6);
        // Everything before the block id is identical; the CRC after it is not.
        assert_eq!(&speaker[..140], &headset[..140]);
    }

    #[test]
    fn the_mic_frame_sits_one_byte_into_the_audio_payload() {
        // [0x31, seq] have been stripped by parse_bluetooth; what remains is
        // one sub-header byte and then the fixed 71-byte frame, exactly where
        // the firmware's verified parser reads it from.
        let mut payload = vec![0xEE; 1 + MIC_OPUS_FRAME_LEN + 3];
        payload[1] = 0xD4; // the TOC every frame on a live link carries
        let frame = mic_frame(&payload).expect("long enough");
        assert_eq!(frame[0], 0xD4);
        assert_eq!(frame.len(), MIC_OPUS_FRAME_LEN);

        assert!(
            mic_frame(&payload[..MIC_OPUS_FRAME_LEN]).is_none(),
            "too short"
        );
    }

    #[test]
    fn microphone_socket_paths_are_scoped_and_sanitised() {
        let runtime_dir = std::path::Path::new("/run/downstream-runtime");
        assert_eq!(
            microphone_socket_path(runtime_dir, "00:11:22:33:44:55").as_deref(),
            Some(std::path::Path::new(
                "/run/downstream-runtime/mic-00_11_22_33_44_55.sock"
            ))
        );
        assert_eq!(
            microphone_socket_name("00:11:22:33:44:55").as_deref(),
            Some("mic-00_11_22_33_44_55.sock")
        );
        assert!(microphone_socket_path(runtime_dir, "../../tmp/escape").is_none());
        assert!(microphone_socket_path(runtime_dir, "7c:66:ef:4c:62").is_none());
    }

    #[test]
    fn merging_honours_the_valid_flags() {
        let mut state = output::DEFAULT_SET_STATE;
        // A game report asking for rumble only: flags allow nothing else.
        let mut wired = [0u8; 62];
        wired[0] = 0x03; // rumble emulation + use rumble
        wired[2] = 0x80; // right motor
        wired[3] = 0x40; // left motor
        wired[44] = 0xAA; // lightbar red — NOT flagged valid
        assert!(output::merge_wired_output(&mut state, &wired));

        assert_eq!(state[2], 0x80);
        assert_eq!(state[3], 0x40);
        assert_eq!(
            state[44],
            output::DEFAULT_SET_STATE[44],
            "unflagged lightbar bytes must not leak through"
        );
        assert_eq!(
            state[5],
            output::DEFAULT_SET_STATE[5],
            "speaker volume is ours until the game flags it"
        );

        // The next report drops the rumble mode: motors must stop, not stick.
        let quiet = [0u8; 62];
        assert!(output::merge_wired_output(&mut state, &quiet));
        assert_eq!(state[2], 0);
        assert_eq!(state[3], 0);
    }

    #[test]
    fn merging_a_flagged_lightbar_takes_all_three_bytes() {
        let mut state = output::DEFAULT_SET_STATE;
        let mut wired = [0u8; 62];
        wired[1] = 0x04; // ALLOW_LED_COLOR
        wired[44] = 0x10;
        wired[45] = 0x20;
        wired[46] = 0x30;
        assert!(output::merge_wired_output(&mut state, &wired));
        assert_eq!(&state[44..47], &[0x10, 0x20, 0x30]);
    }

    #[test]
    fn controller_tuning_changes_only_its_documented_bitfields() {
        let mut state = output::DEFAULT_SET_STATE;
        state[1] = 0x04;
        state[7] = 0xFC;
        state[37] = 0xA8;
        state[2] = 100;
        state[3] = 200;
        state[10] = 0x21;
        state[11] = 0x01;
        state[12] = 0x00;
        state[13] = 0x03;
        let before = state;

        output::apply_controller_tuning(
            &mut state,
            output::ControllerTuning {
                speaker_hardware_gain: 7,
                rumble_intensity_adjustment: 50,
                trigger_intensity_adjustment: 50,
                microphone_source: output::MicrophoneSource::Headset,
            },
        );

        assert_eq!(state[0], before[0] | 0x80, "allow audio control");
        assert_eq!(state[1], before[1] | 0x80, "allow speaker override field");
        assert_eq!(state[7], 0xFE, "preserve every non-MicSelect bit");
        assert_eq!(&state[2..4], &[150, 255], "scale classic rumble");
        assert_eq!(&state[10..16], &[0x21, 0x01, 0x00, 0x05, 0, 0]);
        assert_eq!(state[37], 0xAF, "preserve upper AudioControl2 bits");
        for index in (0..state.len())
            .filter(|index| ![0, 1, 2, 3, 7, 10, 11, 12, 13, 14, 15, 37].contains(index))
        {
            assert_eq!(state[index], before[index], "unexpected byte {index}");
        }
    }

    #[test]
    fn automatic_gain_and_trigger_settings_leave_game_values_unchanged() {
        let mut state = output::DEFAULT_SET_STATE;
        state[36] = 0x76;
        state[37] = 0xB5;
        state[7] = 0xFE;
        let before = state;
        output::apply_controller_tuning(
            &mut state,
            output::ControllerTuning {
                speaker_hardware_gain: 0,
                rumble_intensity_adjustment: 0,
                trigger_intensity_adjustment: 0,
                microphone_source: output::MicrophoneSource::Auto,
            },
        );
        assert_eq!(state, before);
    }

    #[test]
    fn rumble_and_trigger_adjustments_do_not_cross_their_wire_fields() {
        let mut rumble_only = output::DEFAULT_SET_STATE;
        rumble_only[2] = 80;
        rumble_only[3] = 120;
        rumble_only[10..21].copy_from_slice(&[0x21, 0x02, 0, 0x38, 0, 0, 0, 0, 0, 0, 0]);
        let trigger_before = rumble_only[10..21].to_vec();
        output::apply_controller_tuning(
            &mut rumble_only,
            output::ControllerTuning {
                rumble_intensity_adjustment: -50,
                ..output::ControllerTuning::default()
            },
        );
        assert_eq!(&rumble_only[2..4], &[40, 60]);
        assert_eq!(&rumble_only[10..21], trigger_before);

        let mut trigger_only = output::DEFAULT_SET_STATE;
        trigger_only[2] = 80;
        trigger_only[3] = 120;
        trigger_only[10..21].copy_from_slice(&[0x21, 0x02, 0, 0x38, 0, 0, 0, 0, 0, 0, 0]);
        output::apply_controller_tuning(
            &mut trigger_only,
            output::ControllerTuning {
                trigger_intensity_adjustment: -50,
                ..output::ControllerTuning::default()
            },
        );
        assert_eq!(&trigger_only[2..4], &[80, 120]);
        assert_ne!(&trigger_only[10..21], &trigger_before[..]);
    }

    #[test]
    fn signed_feedback_adjustment_scales_official_modes_and_preserves_shape() {
        let mut state = output::DEFAULT_SET_STATE;
        state[10..21].copy_from_slice(&[0x21, 0x02, 0x00, 0x38, 0, 0, 0, 0, 0, 0, 0]);
        state[21..32].copy_from_slice(&[0x25, 0x40, 0x01, 0x07, 0, 0, 0, 0, 0, 0, 0]);

        output::apply_controller_tuning(
            &mut state,
            output::ControllerTuning {
                trigger_intensity_adjustment: -50,
                ..output::ControllerTuning::default()
            },
        );

        assert_eq!(&state[10..21], &[0x21, 0x02, 0, 0x18, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            &state[21..32],
            &[0x25, 0x40, 0x01, 0x03, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn zero_strength_becomes_off_and_unknown_or_malformed_modes_pass_through() {
        let tuning = output::ControllerTuning {
            trigger_intensity_adjustment: -100,
            ..output::ControllerTuning::default()
        };
        let mut state = output::DEFAULT_SET_STATE;
        state[10..21].copy_from_slice(&[0x26, 0x01, 0, 0, 0, 0, 0, 0, 0, 42, 0]);
        state[21..32].copy_from_slice(&[0x22, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        output::apply_controller_tuning(&mut state, tuning);
        assert_eq!(&state[10..21], &[0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&state[21..32], &[0x22, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        let mut malformed = output::DEFAULT_SET_STATE;
        malformed[10..21].copy_from_slice(&[0x21, 0x01, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let before = malformed;
        output::apply_controller_tuning(&mut malformed, tuning);
        assert_eq!(&malformed[10..21], &before[10..21]);

        let mut malformed_weapon = output::DEFAULT_SET_STATE;
        malformed_weapon[10..21].copy_from_slice(&[0x25, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0]);
        let before = malformed_weapon;
        output::apply_controller_tuning(&mut malformed_weapon, tuning);
        assert_eq!(&malformed_weapon[10..21], &before[10..21]);
    }

    #[test]
    fn a_truncated_output_payload_changes_nothing() {
        let mut state = output::DEFAULT_SET_STATE;
        let before = state;
        assert!(!output::merge_wired_output(&mut state, &[0x03, 0x00, 0xFF]));
        assert_eq!(state, before);
    }

    #[test]
    fn the_default_state_matches_the_firmware_vector() {
        // The 0x31 firmware CRC vector embeds this exact template at offset 3,
        // so the two must agree byte for byte.
        let mut out = [0u8; output::SET_STATE_LEN];
        output::build_set_state(&output::DEFAULT_SET_STATE, 3, &mut out);
        assert_eq!(out[3..3 + 63], output::DEFAULT_SET_STATE);
        assert!(crc::verify(&out));
    }
}
