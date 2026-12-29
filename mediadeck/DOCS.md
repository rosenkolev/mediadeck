# MediaDeck

A Bluetooth and DLNA speaker, photos and video on the TV, and HDMI-CEC control of the TV and
receiver, all from the Home Assistant host.

## Before you start

- A Bluetooth adapter, a sound output (3.5 mm jack, HDMI or a USB sound card), and for TV
  control an HDMI port with an HDMI-CEC driver.
- No other program on the host may receive Bluetooth audio.

## Use

1. Start the app and open **MediaDeck** in the sidebar.
2. Press **Pair new phone**: the board is visible for 2 minutes. Pick it in the phone's
   Bluetooth settings.
3. Under **Outputs**, turn on the outputs, and set the one on the TV to **Video & Audio** for
   photos and video.

## Home Assistant

- **DLNA players:** found by Home Assistant (**Settings > Devices & services > DLNA Digital
  Media Renderer**), for text to speech, the media browser and Music Assistant.
- **MQTT entities:** with the Mosquitto broker app, MediaDeck connects by itself: pairing,
  outputs and volumes, the screen, every TV and receiver, and the Activities.

## In the app

- A device plugged in after the app started (a sound card, an HDMI-CEC or Bluetooth adapter)
  shows after the app restarts.
- Phone keys don't work in the app: Home Assistant gives apps no input devices.

All settings are on the app's page and kept in its data folder. More:
[README](https://github.com/rosenkolev/mediadeck#readme).
