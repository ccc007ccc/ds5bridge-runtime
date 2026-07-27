# Module: device-model

What the bridge must look like to an application that wants to play sound to
the controller or record from it.

Status: PipeWire publishes user-facing virtual nodes with the measured channel
maps. It is an audio transport for the Bluetooth-private protocol, not a claim
that a real USB/UCM sound card exists.

## Compatibility levels

| Surface | What it provides | What it does not provide |
|---|---|---|
| PipeWire | named virtual sinks/source, channel positions, desktop routing | `/proc/asound/cards` entry or raw `hw:` PCM |
| Real USB controller | all of the above plus Sony USB identity and UCM | — |

An earlier `snd-aloop` experiment was removed. A loopback card can mimic a PCM
name but cannot reproduce the USB parent, Sony VID/PID, `snd-usb-audio`, UCM
profile selection or jack controls, so keeping it would make the compatibility
surface look more complete than it is.

## The question this answers

A real DualSense connected by USB produces two controller audio devices and one
microphone in a Linux sound panel. This bridge produces one of each. Making
those agree is not cosmetic: an application that copies the real device's
channel map — and any application that queries it before deciding how to
render — gets a different answer from us than from the hardware.

## Measured, from a real controller over USB

Taken with a DualSense plugged in by cable on 2026-07-27, which is the only
way this project has ever seen the device it imitates. Everything above and
below was inference until this table existed.

One ALSA card appears — `card 3 [Controller]: USB-Audio - DualSense Wireless
Controller`, one playback PCM and one capture PCM — and WirePlumber's ACP
splits it, using the UCM profile, into:

| node | channels | positions | description | priority |
|---|---|---|---|---|
| `HiFi__SpeakerHaptic__sink` | 4 | `FL, FR, RL, RR` | Internal Mono Speaker + Haptic Feedback | 90 |
| `HiFi__Speaker__sink` | 1 | `MONO` | Internal Mono Speaker | 90 |
| `HiFi__Mic__source` | 1 | `MONO` | Internal Microphone | 90 |

Underneath them, the raw device the splits feed:

| node | channels | positions | nick |
|---|---|---|---|
| `alsa_output.hw_Controller_0` | 4 | `AUX0..AUX3` | Internal Mono Speaker + Haptic Feedback |
| `alsa_input.hw_Controller_0` | 2 | `AUX0, AUX1` | Internal Microphone |

The headphone variants are absent because nothing was plugged into the jack;
UCM lists them as conflicting devices, so exactly one of the speaker pair and
the headphone pair exists at a time.

Two things this settles that were previously argued from the UCM file alone:

* the four-channel `FL, FR, RL, RR` layout this project publishes **is** what
  the hardware presents — same count, same positions;
* the capture side is two channels at the hardware and **one** channel,
  `MONO`, at the device a user selects. Our mono source matches.

The bridge deliberately uses one stable two-channel ordinary-audio sink rather
than replacing a mono `Speaker` node with a stereo `Headphones` node whenever
the jack changes. With no headphones the encoder folds `FL, FR` to the built-in
mono speaker; with headphones it preserves stereo. The haptic pair stays zero.

The controller also registers a battery (`ps-controller-battery-<mac>`) and two
LEDs (`rgb:indicator`, `white:player-1`), neither of which this project has
ever created — the kernel driver does, and with the uhid hook it does so for
the bridged controller too.

## How a real controller gets there

The chain is longer than it looks, and no part of it exists here:

```
USB descriptors (VID 054C, PID 0CE6)
   └─ snd-usb-audio builds one card
        CardComponents contains "USB054c:0ce6"
          └─ alsa-ucm-conf's USB-Audio.conf matches that regex
               └─ loads Sony/DualSense-PS5-HiFi.conf
                    └─ splits one 4-channel PCM into six devices
```

The production bridge has no composed Sony USB device yet, therefore no
`snd-usb-audio` card, no `CardComponents` string, and no UCM match. PipeWire
currently synthesises the useful desktop end result while the native USB
baseline defines the remaining gap.

The in-tree `dummy_hcd` and the Steam Deck's hardware cannot provide this path:
UAC1 needs isochronous endpoints, stock `dummy_hcd` rejects them, and the Deck
exposes no usable hardware UDC. The optional `ds5bridge_vhci` module is the
project's isochronous-capable virtual-controller path. Stage 6 proves software
root-hub and EP0 enumeration, synchronous feature reports, scheduled
bidirectional interrupt HID, four-channel ISO OUT and two-channel ISO IN with
a single non-Sony full-duplex composite fixture and bounded USB bandwidth. It
does not yet expose a DualSense or native UAC1 card; the composed Sony identity
remains an explicit later acceptance stage.

## What the hardware layer actually is

From the firmware's descriptors, which impersonate the real controller:

| | Playback | Capture |
|---|---|---|
| channels | 4 | 2 |
| format | S16LE | S16LE |
| rate | 48000 | 48000 |
| channel map | **FL, FR, RL, RR** | FL, FR |

The playback map comes from `wChannelConfig = 0x0033` read through the UAC1
position table: bits for front-left, front-right, rear-left, rear-right. The
haptic actuators are the *rear* pair.

This project declares the same four, and did not always: an earlier version
declared `FL, FR, AUX0, AUX1`, which did not match what an application sees
from real hardware.

What that earlier note *also* claimed — that `channelmix` would "happily fold
a stereo client into RL/RR" once the positions were rear channels — is not
what happens here. Measured with a fully decorrelated stereo source (300 Hz
left, 1100 Hz right) played into the 4-channel sink, the haptic block went out
at a peak of **0** for the whole run, while a genuine 4-channel source drove
it to 46. PipeWire is not upmixing into the rear pair, so ordinary stereo
audio does not drive the actuators. That is the behaviour we want, but it was
an assumption until it was measured.

The capture stream is two channels only because the mono sample is duplicated
into both. UCM's `Mic` device takes channel 0 and calls it MONO. Our source is
mono, which is right.

## The six devices

From `/usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5-HiFi.conf`, which is
installed on this machine and is authoritative for the *semantic* layer — the
descriptors cannot express which hardware channel drives which transducer:

| Device | Channels | Hardware channels | Priority |
|---|---|---|---|
| Speaker | 1 | `1` | 100 |
| SpeakerHaptic | 4 | `1, 1, 2, 3` | 200 |
| Headphones | 2 | `0, 1` | 100 |
| HeadphonesHaptic | 4 | `0, 1, 2, 3` | 200 |
| Mic | 1 | capture `0` | 100 |
| Headset | 2 | capture `0, 1` | 100 |

Three things in that table are not guessable and matter:

**The internal speaker is hardware channel 1, not 0.** Channel 1 is shared
between the headphone-right output and the built-in speaker.

**`SpeakerHaptic` maps both front channels onto channel 1.** That is how
stereo program material is folded onto a mono speaker while the haptics stay
separate — the fold happens in the routing, not in a mixer.

**The haptic variants have priority 200 against 100.** A session manager picks
the haptic-capable device by default, which is why a real controller shows the
richer device as the default one.

The conflict groups make them mutually exclusive in pairs: `Speaker` and
`SpeakerHaptic` conflict with both headphone devices, and vice versa. So at
any moment exactly one output route and one input route are live — but two
output *devices* remain visible, which is what "two controller audio devices"
means.

## Where the route state comes from

On real hardware:

```
input *payload* byte 53, bits 0 and 1  (byte 54 of the report, id included)
  └─ hid-playstation's "Headset Jack" input device
       └─ EV_SW SW_HEADPHONE_INSERT / SW_MICROPHONE_INSERT
            └─ a DualSense-specific quirk inside snd-usb-audio
                 └─ ALSA kcontrols "Headphone Jack" / "Headset Mic Jack"
                      └─ UCM JackControl
                           └─ WirePlumber route availability
```

Everything from the quirk down needs a real sound card and does not exist here.
The top of the chain does: `hid-playstation` binds our uhid device and creates
the same Headset Jack input device. But nothing converts it into route
availability, so the bridge must do that conversion itself.

It already has the input: the hot path stores byte 53 in an atomic for exactly
this reason. What is missing is the other end.

## What we can and cannot express

This is a hard constraint, established by reading the PipeWire and pipewire-rs
sources rather than by hoping:

**A client-created stream can never become a Device with routes.** Only Device
objects carry `EnumRoute`/`Route` params, and `pw_stream` nodes expose a fixed
set of nine params that does not include them. Exporting a real device needs
the `client-device` factory and `pw_core_export`, which pipewire-rs 0.9 does
not wrap at all — its `Device` is proxy-only and libspa has no device or node
module. Reaching it means hand-writing a `spa_device_methods` vtable and
replacing `pw_stream` with a raw `spa_node`: on the order of a thousand lines
of unsafe FFI.

So the design is: **two sinks and one source, arbitrated by the bridge.**

| Node | Channels | Positions | Fed by |
|---|---|---|---|
| audio + haptics | 4 | FL, FR, RL, RR | applications wanting haptics |
| audio only | 2 | FL, FR | speaker/headphones, with haptics zero-filled |
| microphone | 1 | MONO | — |

The 4-channel node takes the higher `priority.session`, mirroring UCM's 200
against 100, so it is chosen by default. The stereo node zero-fills the haptic
block. Speaker-versus-headset is *not* a device distinction — the wire protocol
already selects the destination with one byte, chosen from the jack state — so
it is a property of the stream, not a device the user picks.

That last point is the one place this design deliberately diverges from the
hardware's surface, and the reason is that the hardware's surface exists to
work around a limitation of UAC1 that we do not have.

## Sample rate and buffering

Fixed at 48 kHz because the controller's Opus stream is, and a rate conversion
in the bridge would be a resampler nobody asked for. A client at another rate
is converted by PipeWire, which is where that belongs.

Buffer depth is not fixed. PipeWire's quantum here ranges from 256 to 8192
frames, and one maximum-quantum callback delivers 17 of our 10 ms frames —
170 ms of audio at once. Ring capacity must exceed that or most of every
callback is discarded; a version that bounded it at four frames threw away 76%
of the audio the moment the graph moved to a large quantum.

Both are worth exposing in the interface: the rate as information, the buffer
depth as a latency-versus-robustness choice the user can make.

## Open questions

* Whether a second stereo sink is worth its complexity, or whether one
  4-channel sink with PipeWire folding stereo clients into it is enough in
  practice. The UCM profile says the hardware offers both; nothing yet says a
  user needs both.
* Whether to publish route availability at all without Device objects. The
  jack state can change the *behaviour* invisibly, which is what happens
  today, or it can be surfaced in the bridge's own interface. The former is
  less to explain; the latter is more honest.
* The firmware's descriptors contain a genuine inconsistency — the microphone
  Feature Unit declares one channel while its source terminal declares two —
  which is harmless there and has no meaning here, but is worth not
  reproducing by accident.
