# MediaDeck

A board that plays sound from phones and the network on its sound cards, and controls the TV and
receiver on its HDMI ports.

## Modules

**Module**:
One part of MediaDeck that the user can turn on and off on its own, such as Bluetooth, DLNA, the
sound cards, HDMI-CEC or MQTT. Turning it off stops only that part, at once.
_Avoid_: Feature, service, component

**Plugin**:
A **Module** that is installed separately instead of coming with MediaDeck. It runs as its own
program; otherwise it is used like any other **Module**.
_Avoid_: Add-on, extension

**Contribution**:
One thing a **Module** gives MediaDeck while it is on: a **Source**, an **Output**, a
**Device control**, a **Trigger**, an **Integration**, an **Effect**, a **Converter**, its settings, or a part of the web page. One
**Module** can give several, of several types.
_Avoid_: Capability, feature, connector

**Device**:
A thing around the board that MediaDeck can control, such as a TV, a receiver or an amplifier.
Several **Modules** can know the same **Device**: HDMI-CEC and a remote-control **Module** can both
turn the same TV on.
_Avoid_: Peer, appliance

**Device control**:
A **Contribution** that lets MediaDeck control a **Device** in some way, such as power or input.
It carries no sound or picture. The **Device**'s state is **reported** when the **Device** tells
it (HDMI-CEC), or **assumed** when MediaDeck only remembers what it last sent (infrared, radio).
_Avoid_: Output

**Trigger**:
A **Contribution** that tells MediaDeck something happened, such as a key on a remote, a sensor or a
button on the board.
_Avoid_: Input, sensor, event

**Integration**:
A **Contribution** that shows MediaDeck's state to other software and takes its commands, such as
MQTT for Home Assistant.
_Avoid_: Bridge, connector

**Effect**:
A **Contribution** that changes sound on its way to an **Output**, such as an equalizer.
_Avoid_: Filter, translator, DSP

**Converter**:
A **Contribution** that changes a stream from one format or encoding to another and keeps what it
plays, such as a video from H.265 to H.264.
_Avoid_: Transcoder, translator, Effect

**Rule**:
What MediaDeck does by itself when something happens, such as "when a phone starts playing, start
the Music **Activity**". **Rules** belong to MediaDeck, not to a **Module**.
_Avoid_: Automation

## Home theater

**Activity**:
A named state of the whole setup, such as "Music" or "Watch Android box": which **Devices** are on
and on which input, and what plays on which **Player**. Starting one changes only what differs from
the current one; ending one puts back what it changed, unless someone changed it since.
_Avoid_: Scene, mode, preset

**Session**:
What an **Activity** or **Rule** changed on the **Devices**, kept so it can be put back. A value
someone else changes in the meantime is **taken over** and is not put back.
_Avoid_: Transaction, snapshot

**Connection**:
A cable or link from one connector to another, such as "Android box HDMI to receiver HDMI 2" or
"board optical to amplifier". **Activities** follow **Connections** to choose inputs.
_Avoid_: Route, link, wiring

## Sound

**Output**:
One place the board plays sound on, such as the jack, an optical port, a USB card or an HDMI port.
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
