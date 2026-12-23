# MediaDeck

A board that plays sound from phones and the network on its sound cards, and controls the TV and
receiver on its HDMI ports.

## Sound

**Output**:
One sound card device the board plays on, such as the jack, a USB card or an HDMI port.
_Avoid_: Sink, speaker, device

**Group**:
Two or more **Outputs** that play the same sound in sync. An **Output** is in one **Group** at most.
_Avoid_: Zone, room, sync group

**Player**:
What plays one thing at a time: a **Group**, or an **Output** that is in no **Group**.
_Avoid_: Renderer, zone

**Volume**:
How loud a **Player** plays. A **Group** has its own; an **Output** in no **Group** has its own.
_Avoid_: Main volume, master volume

**Level**:
How loud one **Output** plays inside its **Group**, on top of the **Group**'s **Volume**.
_Avoid_: Output volume, trim

**Default volume**:
The **Volume** or **Level** that comes back after "Default volumes", or when playback starts after a
long silence.

**Source**:
What plays on a **Player**: a phone over Bluetooth, or a stream from the network (DLNA).
On one **Player**, the latest **Source** to start gets the sound.
_Avoid_: Input, stream

**Phones play on**:
The **Player** that phones play on. All phones play on the same **Player**.

## TV

**HDMI port**:
One HDMI connector of the board with TV control (HDMI-CEC). The TV and receiver on it are its
devices.
_Avoid_: Gateway, CEC adapter

**Port's player**:
The **Player** an **HDMI port** belongs to: the one with an **Output** on that port, else the
**Player** that phones play on. The port's TV volume keys change its **Volume**, and the port's
rules follow its playback.
