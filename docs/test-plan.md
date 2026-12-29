# Test plan

A full run of MediaDeck on a real board, as a user would use it: a real browser, real phones over
Bluetooth, a PC that plays over DLNA, a real TV and receiver, and Home Assistant. Run it before a
release and after a change to the board's setup.

The scenarios are one story. Each one starts where the one before left the system, so run them
in order and don't reset anything in between. When a step fails, note it, put the system back as
the step expected, and go on.

The automated tests (`cargo test`, `tests/app.rs`) cover the rules with fake hardware. This plan
covers what only real hardware shows: sound you hear, pictures you see, radios and other programs.

## What you need

| Who or what | Used for |
| --- | --- |
| **Board** | MediaDeck in Docker, with a 3.5 mm jack, HDMI 1 to the TV, HDMI 2 to the receiver (or a USB sound card) |
| **TV** | With HDMI-CEC on; shows photos and videos; has its own remote |
| **Receiver** | AV amplifier on HDMI, with HDMI-CEC on |
| **Speakers on the jack** | A second output, to hear groups and video sound |
| **Phone A** | Android, with a "Bluetooth keyboard" app and a video app (YouTube) |
| **Phone B** | Any phone with Bluetooth audio |
| **PC** | On the same network. Windows: File Explorer **Cast to Device**. Linux: `gupnp-av-cp`. A browser |
| **Home Assistant** | With the Mosquitto broker and the MQTT and DLNA integrations |
| **Media** | A photo (JPEG), a 1080p video with sound (MP4), a song (MP3), all on a web server the board reaches, such as Home Assistant's `/media` |

Names used below: `<board>` is the board's address, `<pw>` the web password.

## 1. Installation

```gherkin
Feature: MediaDeck starts on a clean board

  Scenario: The released image starts
    Given a board with Docker, BlueZ running and no MediaDeck data folder
    And the compose file from deploy/compose.yaml, with WEB_PASSWORD set to <pw> and MQTT_HOST set
    When I run "docker compose up -d"
    Then "docker ps" shows mediadeck as healthy within a minute
    And "docker logs mediadeck" has no error lines
    And the process runs as user 1000, not root ("docker top mediadeck")

  Scenario: The page asks for the password
    Given MediaDeck runs from the last scenario
    When I open http://<board>:8780 in the PC's browser
    Then the page asks for the password
    When I enter a wrong password
    Then the page stays closed
    When I enter <pw>
    Then Home opens

  Scenario: The API refuses requests from other pages
    Given the page is open
    When I run "curl -i http://<board>:8780/api/state -H 'Authorization: Bearer <pw>'" without the X-Web-UI header
    Then the answer is refused
    When I add "-H 'X-Web-UI: 1'"
    Then the answer is the state as JSON

  Scenario: System says what is missing on the host
    Given the page is open
    When I open System
    Then every Module shows "on" or why it is not: Bluetooth, Sound cards, DLNA, HDMI-CEC, Display, MQTT
    And Setup lists only problems that are true for this host, each with a fix and a help link
    And the version is the release that was installed
    When I press "Check again"
    Then the list is the same
```

## 2. Outputs and groups

```gherkin
Feature: Sound cards become outputs and groups

  Scenario: The board's cards are listed
    Given the page from the last act
    When I open Outputs
    Then the jack, HDMI 1, HDMI 2 and the default device are listed, each with its ALSA name
    When I turn on the jack and HDMI 1, set HDMI 1 to "Video & Audio", and press Save
    Then both show "idle"
    And the TV shows a black picture from the board (the screen is ready)

  Scenario: A group plays on two cards in sync
    Given the jack and HDMI 1 are on
    When I create a group "Living room" with the jack and HDMI 1
    Then Home shows one player "Living room" instead of the two outputs
    And "Phones play on" offers "Living room"
    When I choose "Living room" for phones
    Then Home Assistant gets a DLNA player "Living room" within a few minutes

  Scenario: Volumes and delay
    Given the group from the last scenario
    When I set the group's volume to 30 on Home
    Then the slider stays at 30 after the page reloads
    When I set the jack's delay to 100 ms and save
    Then the jack's settings keep 100 ms after a reload
```

## 3. Phones over Bluetooth

```gherkin
Feature: Phones play to the board

  Scenario: Pairing opens only when asked
    Given the board is hidden (Phones says "Hidden")
    When Phone A looks for Bluetooth devices
    Then it doesn't find the board
    When I press "Pair new phone"
    Then the page counts down from 120 s and Phone A finds the board by its name
    When Phone A pairs
    Then the window closes by itself, Phone A shows as connected, and the board is hidden again

  Scenario: Music from the phone plays on the group
    Given Phone A is connected
    When Phone A plays a song
    Then I hear it from the TV speakers and the jack speakers, at the same moment
    And Home shows Phone A, the song's title and artist, and "Bluetooth" as the source
    And Diagnostics shows the SBC stream and no underruns after a minute

  Scenario: Volume goes both ways
    Given Phone A plays
    When I move the phone's volume
    Then the group's slider on Home follows
    When I move the slider on Home
    Then the phone's volume follows

  Scenario: The page controls the phone
    Given Phone A plays
    When I press Pause on Home
    Then the phone pauses
    When I press Next and then Play
    Then the phone plays the next song

  Scenario: The phone is told how late the sound plays
    Given Phone A plays on the group, whose jack has a 100 ms delay
    When I play a video with speech in Phone A's video app
    Then the voice from the speakers matches the lips on the phone's screen
    And with RUST_LOG=debug, the log has no "takes no delay report" line for Phone A
    # A phone without delay reporting shows that line, and its video runs ahead of the sound.

  Scenario: A second phone takes over
    Given Phone A plays
    When I pair Phone B the same way and it plays
    Then Phone B is heard, Phone A is paused, and Home shows Phone B
    When Phone B pauses and Phone A plays again
    Then Phone A is heard
```

## 4. DLNA from the PC and Home Assistant

```gherkin
Feature: Music over the network

  Scenario: The PC plays a song to the group
    Given Phone A plays on "Living room"
    When on the PC I right-click the MP3, choose "Cast to Device" and pick "Living room"
    Then the song plays on both cards and Phone A pauses
    And Home shows the network source and the song's position moving
    When the song ends
    Then Phone A plays again within a few seconds

  Scenario: Home Assistant speaks on the group
    Given Phone A plays
    When Home Assistant runs tts.speak on media_player.living_room
    Then the message is heard, and Phone A pauses and then goes on

  Scenario: Pause stays paused
    Given the PC casts the song again
    When I press Pause on the PC
    Then the sound stops and nothing else starts playing by itself
    When I press Stop on the PC
    Then Phone A goes on after a few seconds
```

## 5. Photos and video on the TV

```gherkin
Feature: The screen

  Scenario: A photo shows next to the music
    Given Phone A plays and the TV is in standby
    When Home Assistant sends the photo with "Play on TV" (the screen entity, or the screen API)
    Then the TV turns on, switches to the board and shows the photo
    And the music goes on without a gap
    And Home shows the photo's title; the address on the page has no access token

  Scenario: A video's sound plays on every output of the group
    Given the photo shows and Phone A plays
    When Home Assistant plays the 1080p video on the screen
    Then Phone A pauses
    And the video's sound comes from the TV speakers and from the jack speakers, together
    And Home shows "Video" as the source of "Living room"
    And the group's volume slider changes the video's sound
    And the System page names the video decoder in use

  Scenario: Lips match the sound
    Given the video plays, with a person speaking
    Then the voice matches the lips on the TV within what you can notice
    When the voice is early, I raise the TV output's "Lip sync" by 50 ms and play the video again
    Then the voice moves later by about that much

  Scenario: A phone that starts playing pauses the video
    Given the video plays
    When Phone A presses play
    Then the video pauses on the TV and Phone A is heard
    When Phone A pauses and I press Resume on Home
    Then the video goes on from where it stopped, with its sound on both cards

  Scenario: The end of the video gives the music back
    Given the video plays
    When it ends
    Then the TV shows black, then goes back to how it was (standby)
    And Phone A plays again

  Scenario: The PC casts a video
    Given Phone A plays
    When on the PC I cast the MP4 to the screen's DLNA player
    Then it plays on the TV with its sound on both cards
    When I press Stop on the PC
    Then the screen goes black and the music comes back

  Scenario: A crash of the player doesn't stop the music
    Given a photo shows and Phone A plays
    When I run "docker exec mediadeck pkill -f mediadeck-player"
    Then the music doesn't stop
    And within a few seconds the photo shows again

  Scenario: The TV turned off by its remote
    Given a photo shows
    When I turn the TV off with its own remote and on again
    Then the photo is back
```

## 6. TV and receiver over HDMI-CEC

```gherkin
Feature: HDMI-CEC control

  Scenario: Devices appear
    Given HDMI-CEC is on for both HDMI ports
    When I open TV
    Then the TV and the receiver are listed with their names and power state
    And Home Assistant has a device for each, with power, input, volume and remote buttons

  Scenario: Power, input and volume from the page
    Given the TV and receiver are on
    When I turn the receiver off and on from the page
    Then it does, and the page follows within the power poll time
    When I change the receiver's volume from the page
    Then the receiver's display shows the new volume

  Scenario: TV remote keys become triggers
    Given Home Assistant has an automation on the "TV remote key" trigger for the red key
    When I press red on the TV's remote while the board's input shows
    Then the automation runs

  Scenario: TV keys control the music
    Given "TV keys control the music" is on for HDMI 1 and Phone A plays
    When I press Pause and then Play on the TV's remote
    Then Phone A pauses and plays

  Scenario: Phone keys work the TV
    Given Phone A paired from the page with its keyboard app
    And "Phone keys control" is set to the TV
    When I press the arrows and OK in the phone's keyboard app
    Then the TV's menu moves and selects
    When I press the phone's volume keys
    Then the receiver's volume changes
```

## 7. Activities and rules

```gherkin
Feature: Activities

  Scenario: "Music" starts when a phone connects
    Given a rule "when a phone connects, start Music" under Activities
    And the receiver is in standby
    When Phone A connects and plays
    Then the receiver turns on and switches to the board's input
    And Home Assistant's Activity select shows "Music"

  Scenario: "All off"
    Given Music runs
    When I choose "All off" in Home Assistant's Activity select
    Then the TV and receiver go to standby, and the select shows None
```

## 8. Home Assistant over MQTT

```gherkin
Feature: MQTT entities

  Scenario: Entities are found
    Given MQTT is on and the broker is reachable
    Then Home Assistant shows the pairing switch, outputs and volumes, the screen, the phone,
      the Activity select, and the setup problem sensor
    When I turn the pairing switch on in Home Assistant
    Then the page counts down the pairing window

  Scenario: A Module turned off leaves its entities unavailable
    Given the entities from the last scenario
    When I turn Bluetooth off in Settings and save
    Then the pairing switch and the phone's media buttons are unavailable in Home Assistant
    And the output entities stay available
    When I turn Bluetooth on again
    Then they are available, and Phone A connects again by itself

  Scenario: Another program scans for Bluetooth devices
    Given Home Assistant's Bluetooth integration uses the same adapter with active scanning
    Then System shows "Another program scans for Bluetooth devices", with its fixes
    When I turn on passive scanning in Home Assistant's Bluetooth integration
    Then the note goes away within a minute
```

## 9. Sharing the board with other programs

```gherkin
Feature: MediaDeck gives way

  Scenario: A card held by another program
    Given the jack is on and nothing plays
    When on the host I run "aplay -D plughw:CARD=<jack>,DEV=0 -d 30 song.wav" while MediaDeck is idle
    And Phone A plays
    Then the jack shows "used by another program" and the TV speakers still play Phone A
    And System names the jack and how to find the program

  Scenario: A shared card plays with the other program
    Given the compose file has "ipc: host"
    When I turn on "Share with other programs" for the jack and save
    And on the host I run "aplay -D \"plug:'dmix:CARD=<jack>,DEV=0'\" song.wav" while Phone A plays
    Then both are heard on the jack at the same time

  Scenario: An HDMI-CEC port used by another program
    Given HDMI 2's port is free
    When I stop MediaDeck, run "cec-ctl -d /dev/cec1 --playback" on the host, and start MediaDeck
    Then HDMI 2 shows "used by another program" and HDMI 1 works
    When I clear it with "cec-ctl -d /dev/cec1 --clear"
    Then HDMI 2 opens within a minute

  Scenario: The adapter switched off on the host
    When I run "bluetoothctl power off" on the host
    Then System shows "Bluetooth is switched off" and MediaDeck doesn't switch it on
    When I run "bluetoothctl power on"
    Then the problem goes away and Phone A connects again
```

## 10. Keeping going

```gherkin
Feature: Restarts and devices that come and go

  Scenario: Settings survive a restart
    Given the groups, outputs, rules and paired phones from the acts above
    When I run "docker compose restart"
    Then everything is as before, and Phone A connects by itself

  Scenario: A USB sound card plugged in and out
    When I plug in a USB sound card
    Then Outputs lists it within a few seconds, without a restart
    When I unplug it while it plays
    Then it shows "unavailable" and the other outputs go on

  Scenario: The network drops
    Given Phone A plays
    When I unplug the board's network for a minute
    Then the music from Phone A goes on
    And after the network is back, the page and Home Assistant show the state again
```

## 11. The Home Assistant app

Run on a Home Assistant OS host instead of Docker, after the acts above or on their own.

```gherkin
Feature: MediaDeck as a Home Assistant app

  Scenario: Install from the repository
    Given Home Assistant OS with the Mosquitto broker app
    When I add https://github.com/rosenkolev/mediadeck under Settings > Apps > App store > Repositories
    Then MediaDeck is offered, with its icon and the version of the release
    When I install and start it
    Then "MediaDeck" opens in the sidebar without a password
    And MQTT entities appear without any MQTT settings

  Scenario: What the app can't do is said
    Given the app runs
    When I open System
    Then it shows "Devices plugged in later need a restart of the app"
    And Phones doesn't offer "Phone keys control"

  Scenario: The password for the direct address
    When I set web_password in the app's options and restart it
    Then http://<host>:8780 asks for it, and the sidebar page still doesn't
```

## Afterwards

Write down what failed, with the time, so the log can be found (`docker logs mediadeck`). Put the
board back: the old outputs and groups, phones paired as before, the TV and receiver in standby.
