//! The Opus codecs, configured the way the controller was proven to accept.
//!
//! Every parameter here is copied from the firmware's `init_speaker_encoder`,
//! which was verified against real hardware, not from Opus documentation:
//! 48 kHz, 10 ms frames, restricted-lowdelay (CELT only), constant bitrate at
//! 160 kbit/s — which at 10 ms comes to exactly the 200 bytes the `0x36`
//! speaker block holds. The firmware additionally clamped bandwidth and
//! complexity to survive on a 320 MHz microcontroller; on a host CPU those
//! cost quality for nothing and are deliberately not carried over.
//!
//! The microphone stream arrives as fixed 71-byte CBR packets whose TOC byte,
//! captured from a live link, is always `0xD4`: config 26 — CELT-only,
//! superwideband — with the stereo bit set and one 10 ms frame. The DualSense
//! has a two-microphone array, so stereo is what it has to send.
//!
//! The real USB device exposes two PCM channels and Sony's ALSA UCM profile
//! selects AUX0 for the mono "Mic" source. The private Bluetooth stream is
//! decoded as stereo so the two encoded channels can be tested separately
//! instead of being irreversibly downmixed by libopus.
//!
//! This was wrong for a while in an instructive way: the fixture shipped in
//! these tests was `0xB0` — CELT, *wideband*, *mono* — copied from the
//! firmware's `decoder_benchmark_opus`, which is a benchmark input compiled
//! only under a profiling flag, not a capture of the link. The tests claimed
//! to check "a real controller's bytes" and checked a packet shape the
//! controller never sends. Both frames now ship, the live one first.

use ds5bridge_protocol::protocol::output::SPEAKER_OPUS_LEN;
use ds5bridge_protocol::protocol::MIC_OPUS_FRAME_LEN;

/// Everything runs at the controller's clock.
pub const SAMPLE_RATE: u32 = 48_000;
/// 10 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 480;
/// 200 bytes per 10 ms frame — the size of the 0x36 speaker block.
const SPEAKER_BITRATE: i32 = 160_000;

/// Bluetooth microphone channel currently selected for the A/B hardware test.
///
/// This selects AUX0, matching the internal microphone route exposed by
/// Sony's native USB ALSA profile. AUX1 was tested separately without changing
/// any other part of the audio path.
pub const MIC_AUX_CHANNEL: usize = 0;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("opus: {0}")]
    Opus(#[from] opus::Error),
    #[error("encoder produced {got} bytes, the speaker block holds {want}")]
    WrongFrameSize { got: usize, want: usize },
}

type Result<T> = std::result::Result<T, Error>;

/// Encodes the speaker pair into the fixed 200-byte block.
pub struct SpeakerEncoder {
    encoder: opus::Encoder,
    stereo: bool,
}

impl SpeakerEncoder {
    pub fn new() -> Result<Self> {
        let mut encoder = opus::Encoder::new(
            SAMPLE_RATE,
            opus::Channels::Stereo,
            // Restricted low delay is what forces CELT-only frames, which is
            // the mode every verified capture of the real accessories uses.
            opus::Application::LowDelay,
        )?;
        encoder.set_bitrate(opus::Bitrate::Bits(SPEAKER_BITRATE))?;
        // CBR is not a preference: the 0x36 layout has a fixed 200-byte slot,
        // so a variable-size frame would have to be padded or dropped.
        encoder.set_vbr(false)?;
        // The controller's built-in speaker is mono — the ALSA UCM profile
        // for a real DualSense calls it "Internal Mono Speaker", and only the
        // 3.5 mm jack is stereo. Coding two channels into it splits a fixed
        // 200-byte budget between a channel that plays and one that does not.
        // Start folded; the jack state moves it.
        encoder.set_force_channels(Some(opus::Channels::Mono))?;
        Ok(SpeakerEncoder {
            encoder,
            stereo: false,
        })
    }

    /// Follow the headset jack: stereo into headphones, mono into the
    /// built-in speaker. Cheap and idempotent, so the caller can just say
    /// what the controller currently reports.
    pub fn set_stereo(&mut self, stereo: bool) -> Result<()> {
        if self.stereo == stereo {
            return Ok(());
        }
        self.encoder.set_force_channels(Some(if stereo {
            opus::Channels::Stereo
        } else {
            opus::Channels::Mono
        }))?;
        self.stereo = stereo;
        Ok(())
    }

    /// Encode one 10 ms stereo frame (480 samples per channel, interleaved).
    pub fn encode(
        &mut self,
        pcm: &[i16; FRAME_SAMPLES * 2],
        out: &mut [u8; SPEAKER_OPUS_LEN],
    ) -> Result<()> {
        let written = self.encoder.encode(pcm, out)?;
        if written != SPEAKER_OPUS_LEN {
            // CBR at this bitrate always produces exactly 200 bytes; anything
            // else means the encoder is not configured the way the wire
            // format requires, and sending it would corrupt the block.
            return Err(Error::WrongFrameSize {
                got: written,
                want: SPEAKER_OPUS_LEN,
            });
        }
        Ok(())
    }
}

/// Decodes the microphone's 71-byte stereo frames and selects one AUX channel.
pub struct MicDecoder {
    decoder: opus::Decoder,
    stereo: [i16; FRAME_SAMPLES * 2],
}

impl MicDecoder {
    pub fn new() -> Result<Self> {
        Ok(MicDecoder {
            decoder: opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo)?,
            stereo: [0; FRAME_SAMPLES * 2],
        })
    }

    fn decode_selected_channel(&mut self, packet: &[u8], out: &mut [i16]) -> Result<usize> {
        let stereo_len = (out.len() * 2).min(self.stereo.len());
        let samples = self
            .decoder
            .decode(packet, &mut self.stereo[..stereo_len], false)?;
        for (output, input) in out[..samples]
            .iter_mut()
            .zip(self.stereo[..samples * 2].chunks_exact(2))
        {
            *output = input[MIC_AUX_CHANNEL];
        }
        Ok(samples)
    }

    /// Decode one frame; returns the AUX0 samples written.
    pub fn decode(
        &mut self,
        frame: &[u8; MIC_OPUS_FRAME_LEN],
        out: &mut [i16; FRAME_SAMPLES],
    ) -> Result<usize> {
        self.decode_selected_channel(frame, out)
    }

    /// Decode a packet of any length. The microphone's frames are fixed at 71
    /// bytes, but the speaker's are 200, and the loopback check needs both.
    pub fn decode_slice(&mut self, packet: &[u8], out: &mut [i16]) -> Result<usize> {
        self.decode_selected_channel(packet, out)
    }

    /// Fill in for one lost frame, letting the codec extrapolate rather than
    /// leaving a hard click of silence.
    pub fn conceal(&mut self, out: &mut [i16; FRAME_SAMPLES]) -> Result<usize> {
        self.decode_selected_channel(&[], out)
    }
}

/// Peak amplitude of a frame, for the UI's level meter.
pub fn peak(samples: &[i16]) -> u16 {
    samples
        .iter()
        .map(|sample| sample.unsigned_abs())
        .max()
        .unwrap_or(0)
}

/// Microphone packets, both 71-byte CBR at 48 kHz, 10 ms. Public because
/// other modules' tests want a controller's bytes rather than our own
/// encoder's.
#[doc(hidden)]
pub mod tests_support {
    /// What the controller actually sends, taken off a live Bluetooth link by
    /// the `DS5_CODEC_DEBUG` instrument. TOC `0xD4` = config 26 (CELT-only,
    /// superwideband), stereo bit set, one frame. Every frame observed on the
    /// link carried this TOC.
    pub const CAPTURED_MIC_FRAME: [u8; super::MIC_OPUS_FRAME_LEN] = [
        0xd4, 0x7e, 0xf5, 0xa6, 0x28, 0x4e, 0xb4, 0x5d, 0xa4, 0x57, 0xf7, 0xcc, 0x34, 0x1a, 0x7d,
        0x84, 0x66, 0x80, 0xd8, 0x48, 0x51, 0x97, 0x78, 0xbf, 0x51, 0x99, 0x0f, 0xc9, 0x95, 0xbe,
        0x5e, 0x77, 0x65, 0xd1, 0xb9, 0x0c, 0x9f, 0x20, 0x35, 0x9d, 0x9f, 0xed, 0xda, 0x72, 0x23,
        0xbd, 0x0b, 0x56, 0x1c, 0xae, 0x70, 0xcc, 0x6a, 0xfa, 0xbd, 0xd1, 0xf6, 0x76, 0x20, 0x44,
        0xdd, 0xae, 0xfd, 0x27, 0x50, 0x4d, 0x26, 0xb6, 0x63, 0x9d, 0x1c,
    ];

    /// The firmware's `decoder_benchmark_opus` input: TOC `0xB0`, CELT
    /// wideband *mono*. Not a capture of this link — it is compiled only
    /// under a profiling flag — but it is a valid packet of a different
    /// shape, so it keeps the decoder honest about not assuming the one
    /// above.
    pub const BENCHMARK_MIC_FRAME: [u8; super::MIC_OPUS_FRAME_LEN] = [
        0xb0, 0x53, 0xfc, 0xaa, 0xa5, 0x93, 0x9b, 0x45, 0x44, 0x04, 0x53, 0x15, 0x32, 0x58, 0xc9,
        0xde, 0x7b, 0x57, 0x19, 0x98, 0xc8, 0x59, 0x1a, 0x20, 0x89, 0x4e, 0x94, 0xc9, 0xc3, 0x15,
        0xc3, 0x59, 0xe2, 0xce, 0x6b, 0x83, 0xc4, 0x01, 0x44, 0x7f, 0x81, 0x6e, 0xdb, 0x92, 0xe0,
        0xaf, 0x48, 0x6f, 0x4e, 0xb0, 0x06, 0x2a, 0xb8, 0x06, 0x94, 0x5e, 0xcf, 0x0e, 0x75, 0x09,
        0xda, 0xa1, 0x8a, 0x42, 0x79, 0x64, 0x15, 0xb8, 0x1a, 0x20, 0xfc,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::tests_support::{BENCHMARK_MIC_FRAME, CAPTURED_MIC_FRAME};

    #[test]
    fn the_shipped_capture_is_the_shape_the_controller_really_sends() {
        // Every microphone frame observed on a live link carried TOC 0xD4.
        // The fixture was 0xB0 for a while — the firmware's benchmark input,
        // a mono wideband packet the controller never sends — so a test that
        // claimed to check "a real controller's bytes" checked a shape that
        // could not occur. Pinning the TOC is what stops that recurring.
        let toc = CAPTURED_MIC_FRAME[0];
        assert_eq!(toc, 0xD4, "the live link's TOC");

        let config = toc >> 3;
        assert!(config >= 16, "config {config} is not CELT-only");
        assert_eq!((config - 16) / 4, 2, "config {config} is not superwideband");
        assert_eq!((config - 16) % 4, 2, "config {config} is not 10 ms");
        assert_eq!(toc & 0x04, 0x04, "the controller's microphone is stereo");
        assert_eq!(toc & 0x03, 0, "one frame per packet");
    }

    #[test]
    fn a_differently_shaped_packet_still_decodes() {
        // The benchmark frame is mono and wideband. Decoding it proves the
        // decoder reads the packet rather than assuming the live shape.
        let mut decoder = MicDecoder::new().unwrap();
        let mut pcm = [0i16; FRAME_SAMPLES];
        let samples = decoder.decode(&BENCHMARK_MIC_FRAME, &mut pcm).unwrap();
        assert_eq!(samples, FRAME_SAMPLES, "10 ms at 48 kHz whatever the shape");
    }

    #[test]
    fn every_speaker_frame_is_exactly_the_block_size() {
        let mut encoder = SpeakerEncoder::new().unwrap();
        let mut out = [0u8; SPEAKER_OPUS_LEN];
        // Silence, a tone, and noise-ish content must all come out CBR.
        let silence = [0i16; FRAME_SAMPLES * 2];
        encoder.encode(&silence, &mut out).unwrap();

        let mut tone = [0i16; FRAME_SAMPLES * 2];
        for (index, pair) in tone.chunks_exact_mut(2).enumerate() {
            let value = (f32::sin(index as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0)
                * 12_000.0) as i16;
            pair[0] = value;
            pair[1] = value / 2;
        }
        encoder.encode(&tone, &mut out).unwrap();

        let mut busy = [0i16; FRAME_SAMPLES * 2];
        let mut state = 0x12345678u32;
        for sample in busy.iter_mut() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *sample = (state >> 17) as i16;
        }
        encoder.encode(&busy, &mut out).unwrap();
    }

    #[test]
    fn folding_to_mono_and_back_keeps_the_frame_size() {
        // The wire slot is 200 bytes whatever the channel count; only the
        // bits-per-channel changes.
        let mut encoder = SpeakerEncoder::new().unwrap();
        let mut out = [0u8; SPEAKER_OPUS_LEN];
        let mut tone = [0i16; FRAME_SAMPLES * 2];
        for (index, pair) in tone.chunks_exact_mut(2).enumerate() {
            let value = (f32::sin(index as f32 * 2.0 * std::f32::consts::PI * 700.0 / 48_000.0)
                * 9_000.0) as i16;
            pair[0] = value;
            pair[1] = -value; // hard-panned, so a fold is not a no-op
        }
        encoder.encode(&tone, &mut out).unwrap();
        encoder.set_stereo(true).unwrap();
        encoder.encode(&tone, &mut out).unwrap();
        encoder.set_stereo(false).unwrap();
        encoder.encode(&tone, &mut out).unwrap();
    }

    #[test]
    fn speaker_frames_are_celt_ten_millisecond_frames() {
        // The controller's own accessories speak CELT 10 ms; a SILK or 20 ms
        // TOC would be a config regression this test pins down. Config >= 16
        // in the TOC top five bits means CELT-only.
        let mut encoder = SpeakerEncoder::new().unwrap();
        let mut out = [0u8; SPEAKER_OPUS_LEN];
        let silence = [0i16; FRAME_SAMPLES * 2];
        encoder.encode(&silence, &mut out).unwrap();
        let config = out[0] >> 3;
        assert!(config >= 16, "TOC config {config} is not CELT-only");
        // CELT configs cycle 2.5/5/10/20 ms; index 2 within the group is 10ms.
        assert_eq!((config - 16) % 4, 2, "TOC config {config} is not 10 ms");
    }

    #[test]
    fn a_real_controller_frame_decodes_to_a_full_frame_of_audio() {
        let mut decoder = MicDecoder::new().unwrap();
        let mut pcm = [0i16; FRAME_SAMPLES];
        let samples = decoder.decode(&CAPTURED_MIC_FRAME, &mut pcm).unwrap();
        assert_eq!(samples, FRAME_SAMPLES, "10 ms at 48 kHz");
        assert!(
            peak(&pcm) > 100,
            "the capture contains speech, not silence; got peak {}",
            peak(&pcm)
        );
    }

    #[test]
    fn microphone_mono_matches_the_selected_aux_channel() {
        let mut decoder = MicDecoder::new().unwrap();
        let mut mono = [0i16; FRAME_SAMPLES];
        let samples = decoder.decode(&CAPTURED_MIC_FRAME, &mut mono).unwrap();

        let mut reference = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo).unwrap();
        let mut stereo = [0i16; FRAME_SAMPLES * 2];
        let reference_samples = reference
            .decode(&CAPTURED_MIC_FRAME, &mut stereo, false)
            .unwrap();

        assert_eq!(samples, reference_samples);
        assert!(mono
            .iter()
            .zip(stereo.chunks_exact(2))
            .all(|(actual, pair)| *actual == pair[MIC_AUX_CHANNEL]));
    }

    #[test]
    fn captured_microphone_channels_are_not_sample_identical() {
        let mut decoder = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo).unwrap();
        let mut stereo = [0i16; FRAME_SAMPLES * 2];
        let samples = decoder
            .decode(&CAPTURED_MIC_FRAME, &mut stereo, false)
            .unwrap();

        let mut differing = 0usize;
        let mut maximum_difference = 0u16;
        let mut left_energy = 0u64;
        let mut right_energy = 0u64;
        let mut difference_energy = 0u64;
        for pair in stereo[..samples * 2].chunks_exact(2) {
            let left = i32::from(pair[0]);
            let right = i32::from(pair[1]);
            let difference = left - right;
            differing += usize::from(difference != 0);
            maximum_difference =
                maximum_difference.max(difference.unsigned_abs().min(u32::from(u16::MAX)) as u16);
            left_energy += (left * left) as u64;
            right_energy += (right * right) as u64;
            difference_energy += (difference * difference) as u64;
        }

        eprintln!(
            "captured microphone stereo: differing={differing}/{samples} max_difference={maximum_difference} left_energy={left_energy} right_energy={right_energy} difference_energy={difference_energy}"
        );
        assert_ne!(differing, 0, "the captured channels are exact copies");
    }

    #[test]
    fn a_roundtrip_survives_with_recognisable_energy() {
        // Not bit exactness — it is a lossy codec — but a tone in must come
        // out as signal, not as silence or garbage.
        let mut encoder = SpeakerEncoder::new().unwrap();
        let mut packet = [0u8; SPEAKER_OPUS_LEN];
        let mut tone = [0i16; FRAME_SAMPLES * 2];
        for (index, pair) in tone.chunks_exact_mut(2).enumerate() {
            let value = (f32::sin(index as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0)
                * 16_000.0) as i16;
            pair[0] = value;
            pair[1] = value;
        }
        let mut decoder = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo).unwrap();
        let mut decoded = [0i16; FRAME_SAMPLES * 2];
        // Feed a few frames so the codec settles past its startup transient.
        for _ in 0..4 {
            encoder.encode(&tone, &mut packet).unwrap();
            decoder.decode(&packet, &mut decoded, false).unwrap();
        }
        assert!(peak(&decoded) > 4_000, "tone lost: peak {}", peak(&decoded));
    }

    #[test]
    fn concealment_produces_a_frame_rather_than_an_error() {
        let mut decoder = MicDecoder::new().unwrap();
        let mut pcm = [0i16; FRAME_SAMPLES];
        decoder.decode(&CAPTURED_MIC_FRAME, &mut pcm).unwrap();
        let samples = decoder.conceal(&mut pcm).unwrap();
        assert_eq!(samples, FRAME_SAMPLES);
    }
}
