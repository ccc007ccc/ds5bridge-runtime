# Module: device model

The production bridge exposes the same Linux device model as one DualSense
connected by USB. It does not create independent fake HID and audio devices.

## Shared USB parent

The host enumerates one Sony `054c:0ce6` composite parent with:

- the measured wired HID descriptor and controller-derived Feature reports;
- one UAC1 playback interface with four S16LE 48 kHz channels;
- one UAC1 capture interface with two S16LE 48 kHz channels.

`hid-playstation` and `snd-usb-audio` bind through their normal device matching.
The installed Sony UCM profile sees `USB054c:0ce6` and creates the same semantic
routes used for cabled hardware.

## Expected sound devices

Measured from a real USB DualSense, the raw card contains one four-channel
playback PCM and one two-channel capture PCM. UCM normally presents:

| Route | User channels | Hardware mapping |
|---|---:|---|
| Speaker | 1 | built-in mono speaker |
| Speaker + Haptics | 4 | mono speaker plus rear L/R actuators |
| Headphones | 2 | headset L/R |
| Headphones + Haptics | 4 | headset L/R plus rear L/R actuators |
| Mic | 1 | controller microphone |
| Headset | 2 | headset capture pair |

Conflict groups choose the speaker or headphone pair according to jack state.
With no headset, desktop panels should show the speaker routes and microphone;
with a headset, the corresponding headphone/headset routes replace them. They
must all belong to one card, not accumulate as independent project nodes.

## Channel maps

Raw playback uses `FL, FR, RL, RR`. The rear pair is the two voice-coil haptic
actuators. Raw capture uses two channels because the hardware UAC plane does;
the normal UCM Mic route selects channel 0 as mono.

Ordinary stereo playback must not be copied into the haptic pair by DS5Bridge.
Applications that want HD haptics address the four-channel route. UCM performs
the same speaker/headphone semantic mapping as it does for a cabled controller.

The one- and two-channel speaker/headphone routes are Linux UCM convenience
views of that same raw PCM, not additional USB Audio render interfaces. The
packaged WirePlumber rule keeps them visible to Linux desktops but removes USB
ancestry from those convenience nodes for compatibility APIs. The matching
`SpeakerHaptic` or `HeadphonesHaptic` four-channel node remains the only render
endpoint associated with the emulated controller's USB Container ID. The rule
matches the project VHCI card by long name and never changes a cabled
controller.

## HID children

Because the HID interface is on the same Sony parent, `hid-playstation` creates
the normal input, touchpad, gyro/accelerometer, battery, RGB/player LEDs and
output-report interfaces. Hardware and firmware information are served from the
connected controller's cached Feature reports. Only the exposed MAC is derived.

## Jack route

Input report payload byte 53 carries headphone and microphone insertion state.
The bridge preserves it in the wired input report. The normal
`hid-playstation`/`snd-usb-audio`/UCM route path is expected to turn that into
jack availability; DS5Bridge does not publish a parallel software route model.

## Internal plumbing card

The device side of UAC necessarily creates an ALSA card used by the bridge to
exchange PCM with the host side. It has id `DS5BridgeInt`, is project-owned and
is hidden from desktop session managers by a volatile udev rule. Seeing this
card in KDE or PipeWire is a cleanup/configuration failure. Seeing the host-side
Sony card is expected.

## Compatibility rule

Software may identify the controller by USB ancestry, VID/PID, HID descriptor,
Feature reports, `hid-playstation`, ALSA card components, UCM route names or raw
PCM/HID access. The bridge must satisfy those normal surfaces rather than add
per-application adapters.

## Acceptance

Repeated start/stop must return to the exact baseline object set. One session
may add one USB parent and one host controller sound card only. Hardware tests
compare sysfs, udev, hidraw, ALSA, UCM, PipeWire and KDE views against a cabled
controller, including headset insertion/removal.
