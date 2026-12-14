# Lights, sounds and button feedback

Your OpenMesh radio can tell you what it is doing without a phone: a small light on the board
(the **notification LED** — a light-emitting diode, the tiny lamp) pulses, and on some boards a
**buzzer** (a little speaker) chirps. This page explains what the patterns mean, what your board
can and cannot show, and how to turn the feedback down.

## What it is

Each supported radio board has slightly different hardware. One board's single light can show two
colours (red or green), one board has two separate lights, and only two of the four have a buzzer.
What the radio software promises is the **pattern**: a fixed number of pulses, some with a chirp,
for each thing that happens. The same pattern means the same thing on every board — only which
colour is used and whether there is a sound differ, and some boards have neither.

This local feedback is a second, independent way to see the node's state. It never replaces the
companion app: the app still shows messages, delivery ticks, battery level and errors. There is
also no pattern for "off": when the radio has no power the light is simply out, and the radio
software has no way to keep an indicator alive after the device is switched off. Only the
"device on" (pattern-free solid light during boot) is shown.

## Why it matters

A radio on a shelf, in a pocket or on a solar pole often runs without a phone attached. Without a
light or a beep you cannot tell whether it finished booting, found the mesh, received a message,
delivered one, or had a transmission refused. The patterns answer that at a glance — and they are
also a hint for troubleshooting when the app is not connected.

## What the patterns mean

Patterns are short. You may see one interrupted by a more urgent one (a low-battery warning
outranks a message, for example); the radio queues up to four events, plays them one after another
with a tiny gap so they do not merge, and drops ones that are too old to be useful. A pattern that
stops halfway has been replaced by something more urgent.

| What you see (and hear) | What it means |
| --- | --- |
| Light stays on solid | The radio is starting up. It stays solid until it is ready or another event arrives. If quiet mode is on, the radio stays dark at boot instead — that is expected. |
| Two short pulses, the first with a chirp, then one pulse | Ready: the node is set up and its radio chip started. |
| One quick pulse | The radio received its first frame — mesh traffic from another node, or a node announcing itself. |
| Two medium pulses, no chirp | A companion app (phone or laptop) connected over USB or Bluetooth. |
| Three pulses, the first two with chirps | A direct (person-to-person) message arrived. |
| Two pulses, the first with a chirp | A channel (group chat) message arrived. |
| One long pulse with a chirp | Delivery: a message was acknowledged — the same event as the double tick in the app. |
| Four quick pulses, the first three with chirps | A transmission was refused, usually because the radio's allowed airtime (its share of time on air) is used up, or the send failed. The radio waits and tries again later. |
| Three slow pulses, the first with a chirp | Battery is low. |
| Five pulses, the first two with chirps | Battery is critically low. Charge the node or shut it down. |
| Three pulses, the first with a chirp, with longer gaps | Charge complete: the battery has finished charging and is full — only on boards that can tell when charging finishes. This is not shown when charging starts. |
| One tiny pulse | Your short button press was seen. |
| Two pulses, the first with a chirp, after holding the button for 3 seconds | Long press: the radio is announcing itself to the mesh (useful when a peer cannot find it yet). |
| Four long pulses, the first with a chirp | An error: the radio or its settings need attention. Open the app and check the radio status. |

## Colour: why green is not a warning light

A single light can only show the colour its wiring gives it; the radio software cannot invent a
colour the board does not have. On some boards it can choose *which* of the board's colour
channels to light. This matters because a steady green light is easy to read as "everything is
fine", so green is deliberately **not** the notification colour.

* The RAK4631 board has a green light and a separate blue light. Notifications use the **blue**
  one, and the green one stays off.
* The T1000-E has **one** physical indicator with two colour channels: a green one and a red one.
  Notifications use the **red** channel and the green one stays off. There is no blue channel on
  this board, and the indicator is not an RGB light — it cannot mix colours, only light red or
  green.
* The Seeed Solar P1 and Heltec Tracker each have a single light, and the published board
  information does not name its colour.

On every board the meaning is carried by the **rhythm** — how many pulses and how long they are —
not by colour. Colour only avoids the misleading green. The light is never the only place the
information appears: the app shows the same events and messages. The patterns are therefore
readable without telling colours apart, though a light in bright sunlight is still easy to miss.

## Sound on some boards

Only the T1000-E and RAK4631 are documented with a buzzer, and both are conditional: the T1000-E
buzzer is driven with a simple on/off signal, and some small buzzers need a steady level while
others need a changing tone, so whether the fitted part is actually audible still needs hardware
testing; the RAK4631 buzzer is an optional module that may not be fitted. **Sound is off by
default on every board** — it is an opt-in, turned on with `ui.sound=1`, until the buzzer has been
checked on real hardware. Boards without a buzzer silently skip the chirps and still show the light
pattern. A board that cannot tell when charging finishes never shows the battery-full pattern —
that is a hardware limit, not a fault.

## Turning it down: quiet mode and the four settings

Four settings control the feedback. They are ordinary key/value settings accepted by the radio;
use your companion app or the bridge to change them.

| Setting | What it does |
| --- | --- |
| `ui.quiet` | `1` turns **everything** off: all light and sound, including boot, ready, button and error patterns, and clears anything pending. A blunt "no notifications" switch. |
| `ui.led` | `0` turns off the light only; sound can still play. |
| `ui.sound` | Sound is off by default. `1` turns the chirps on (only if your board has a buzzer); `0` keeps them off; light can still play either way. |
| `ui.heartbeat` | `0` turns off only the idle heartbeat blink; event patterns still play. |

Quiet mode overrides the other two output settings. The trade-off is simple: silence also hides
the low-battery and error patterns, so you get no local warning until you open the app. If you
only want a calm desk, prefer `ui.heartbeat=0` or `ui.sound=0` over full quiet mode.

## Power trade-off of the heartbeat

When enabled, the radio flashes the light for a tiny moment every 10 seconds while idle so you can
tell it is alive. That is a tiny fraction of the power the radio uses just listening, but on a
solar node every unnecessary blink adds up, so the heartbeat is **on by default only on the
non-solar boards** (T1000-E and Heltec Tracker) and **off by default on the solar boards** (RAK4631
solar enclosure and Seeed Solar P1). The exact current draw of the light and buzzer has not been
measured; treat the heartbeat as a small, deliberate cost, not a free feature.

## Troubleshooting

| Symptom | Likely cause | What to do |
| --- | --- | --- |
| The light never comes on | The board has no notification light, quiet mode is on, `ui.led=0`, or the battery is empty | Check the board list in the hardware docs; check the four settings; charge or power the node. |
| There is never a sound | Sound is off by default; the board has no buzzer, the optional module is not fitted, `ui.sound=1` has not been set, or quiet mode is on | Sound is an opt-in and is not available on every board; check the board list and the settings. |
| The light stays on for minutes | The node is still booting or stopped before "ready" | Open the app and check the radio status; power-cycle the node. |
| The light blinks once every ~10 seconds | That is the idle heartbeat, not an event | Set `ui.heartbeat=0` if you do not want it. |
| A pattern stops halfway | A more urgent event interrupted it (for example low battery) | Check the app for the more urgent event; this is normal. |
| The battery-full pattern never appears | The board cannot tell when charging finishes; it is not shown when charging starts either | Expected on boards without a charge-done sensor; charge time and battery level are still shown in the app. |
| Unknown pattern after a software update | Patterns can change between software versions | Check the release notes for the version you flashed, or ask in the project chat. |

## Related topics

[Your first mesh in 10 minutes](getting-started.md) · [When something is broken](troubleshooting.md) ·
[Nodes, roles and telemetry](nodes-telemetry.md)
