# HomeSM module role

One zeesm program has two roles. `zeesm serve` is the standalone gateway with its HTTP API, web UI and connectors. `zeesm module` is HomeSM's Zigbee module: HomeSM draws every screen itself from its generic module protocol, and zeesm offers its Zigbee functions there as HomeSM's set-up conversations and operations. Every release build and zeesm's SMHUB package carry both roles (the `homesm-module` feature); a standalone user never runs `zeesm module`, so nothing changes for `zeesm serve`.

The HomeSM core starts the module as

```text
zeesm module --endpoint <socket or pipe> --data <folder> [--memory-mib <n>] [--core-uid <uid>]
```

and connects to the endpoint. The role speaks HomeSM's module protocol (version 1) through HomeSM's module kit (`homesm-modkit`, with `homesm-protocol` and `homesm-base`, the copies in `homesm-kit/`; [Building](building.md#sources)). The kit owns the transport (a WebSocket on a Unix socket, a named pipe on Windows), `hello`, the inventory and values snapshots, cursors, subscriptions, gaps and batching. The role itself is `src/homesm/`. HomeSM's own page for it is `docs/modules/zigbee.md` in the HomeSM repository; it lists the device and capability mapping.

## The two roles

| | `zeesm serve` | `zeesm module` |
|---|---|---|
| Started by | a person, systemd or the hub's OpenRC service | the HomeSM core, for its Zigbee module |
| Stops | SIGTERM, Ctrl+C (Ctrl+Break, console close, sign-out and shutdown on Windows) | the core's shutdown request, SIGTERM or Ctrl+C, or the core's end of the pipe on its standard input closing (the core stopped or died; on Windows a closed pipe reads as an error); each is the same orderly stop. With `--service` (a service manager runs it, with no such pipe) it does not watch the pipe |
| Settings | `zeesm.toml`, the API and the web UI | `zeesm.toml` in the module's data folder, changed by the set-up conversations through `configuration.networks.set` |
| Runs | the application, its network management and the connectors that are on: HTTP API, web UI, MQTT, MCP, ZHA | the application and its network management (start, creation, attach, restore, import, snapshots) |
| Leaves off | the module protocol | the HTTP API, web UI, MQTT, MCP and ZHA connector, administrator credentials, firmware index downloads; nothing listens on the network |
| Networks | any number | one per radio, as many as there are radios |
| Device names | zeesm's own, which people rename | HomeSM's: the module suggests the product's name once and stores no names, rooms or rights |
| People reach it through | the web UI, the API, MQTT, Home Assistant | HomeSM's UI, from the protocol |

## What the module runs

The application (`App`) runs in the same process with zeesm's configuration executor, as in `zeesm serve`: network management (start, creation, attach, restore, import, snapshots) and changes of the networks' settings (`configuration.networks.set`, prepared without the API's listeners, committed to `zeesm.toml` and applied to the running application). A change that would need the program to start again (its API, connectors or catalog) or a move of the data directory is refused (`configuration_unavailable`). No HTTP API, web UI, MQTT, MCP or ZHA connector starts, nothing listens on the network, and no administrator credential is required (`credentials::serve_no_api`). Firmware index sources are empty in the settings the role writes, so nothing is fetched from the internet; the role's update source is the folder `firmware/` in its data folder (`[ota].local_directories`, set again whenever the data folder moved), which zeesm reads only while a firmware check runs ([Firmware updates](#firmware-updates)). The role acts as the `admin` principal inside the application.

The role follows the application's change stream with a held follower: a frozen stream snapshot at start and after a history gap, then `FilteredChanges` after each update. It translates resources, observations and button actions into HomeSM's catalogue and reports them through the kit's notifier, and it turns the core's requests into operation requests (`Action::Submit`), whose `operation` changes give the outcome. The protocol's structs are built with homesm-protocol's constructors and setters; the role answers a request it does not handle with error -32601 (`other => other.refuse()`) and a kind of long operation it does not know with 1002.

HomeSM's `set_level` sets the level and not on and off: the role sends `level.set` with `execute_if_off`, so a light that is off takes the level and comes on at it (HomeSM's quiet hours set a light's level before they turn it on). A light that ignores ExecuteIfOff keeps its old level while off.

A command is confirmed when the device reports what it asked for. The role asks zeesm to wait for that report after the acknowledgement ([confirmation by report](wire-contracts.md#confirmation-by-report), `confirm_within_ms`): a covering's position within 120 s, a thermostat's setpoint or mode and a lock's state within 30 s, anything else within 3 s; zeesm names the expected state (On/Off, Level, Color Control, a covering's position, a lock's state, a fan's mode, a thermostat's setpoint or mode, a maker's setting) and counts a report that arrived between sending and the acknowledgement. Without the report the outcome is `sent`, with the device's acknowledgement as its evidence; a report of another state is `failed`; a command with no state to report (a warning device's start and stop, a covering's stop or motor word, identify) is confirmed by the acknowledgement, and the role asks for no wait.

## What the module role does itself

The module is a thin layer over zeesm's core, as the HTTP API is for the web UI: it calls the core's functions and operations and does itself only what is translation into HomeSM's protocol and catalogue (`src/homesm/translate.rs`, `commands.rs`) and the plumbing of its conversations. A review of `src/homesm/` found what follows; "core" names where the logic is now.

| Found in the module | Now |
|---|---|
| The radio search's own probing: Z-Stack at 115,200 and EmberZNet at 115,200 and 460,800 baud, within 25 s, network coordinators described from their information page only | replaced by zeesm's search and firmware reading (`coordinator_discovery::search`, `radio_sweep`), whose sweep moved into the core from the web UI's TypeScript; the API's `coordinators/read` serves it ([Choosing the radio](#choosing-the-radio)) |
| An SMHUB's radios and their chips, the console and a Bluetooth chip, who holds a port, LTE modems, connection presets | moved into the core (`serial_ports.rs`, `coordinator_discovery`): the API's search lists an SMHUB's radios too, and an identification no longer opens a port another program holds |
| Built-in serial ports listed to set up by hand | removed: the search lists the radios zeesm knows; any port can still be set up by hand |
| Writing `zeesm.toml` | `configuration_file::replace`, zeesm's durable writer |
| A blank radio told by the word "blank" in a message | the operation's error code (`blank_radio`, `coordinator_blank`) |
| Which remotes bind to which lights and groups, with which clusters | zeesm's direct control (`direct_control::query`, the API's `direct-control` collection) |
| Check-up statuses and counts of its own | zeesm's severity and its `attention` and `tips` counts |
| The map's coordinator taken from network address 0 | zeesm's record of the network (`coordinator_identity.coordinator_ieee`) |
| sRGB to xy | `color::rgb_xy`, which `vendor.rs` uses too |
| The limits of 32 group members, 32 scene values and 16 Hue serial numbers, and the serial number rule | `groups::MAX_MEMBERS`, `scenes::MAX_VALUES`, `touchlink::MAX_SERIALS` and `touchlink::serial` |
| A refused operation submitted again at its target's new revision | removed: zeesm's refusal ends the step |
| Network settings changed by rewriting `zeesm.toml` and starting the application again (a new network, the radio reached another way or replaced, a network that starts with the module) | `configuration.networks.set`, as the web UI changes them: `configuration_apply::Controller::execute` prepares a change without the API's listeners for a process that has none, and `commit` and `Activate` apply it to the running application; a network whose radio changes is stopped first (`network.stop`) and started after (`network.start`) |
| When a device joined (`joined_at`), guessed from rejoins and from new devices while pairing was open | zeesm's record of the join (the resource's `joined_at`, [device model](device-model.md)), which survives restarts and which MQTT's `device_joined` reads too |
| A command confirmed by the report that follows it, also after the acknowledgement, with the expected state of coverings, thermostats, locks, fans and makers' settings, and numbers compared within 0.05 | zeesm's confirmation by report (`confirm_within_ms`, `evidence::expectations`, `evidence::settled`), which any API client can ask for |
| The live backup of every network and the data folder (`VACUUM INTO`), with a live checkpoint of each running network first | zeesm's live copy (`backup_live::write`, the API's `POST /api/v1/backup/live`, [backup format](backup-format.md#live-copy-of-the-gateways-data)); the module adds its `zeesm.toml` and turns the file list into HomeSM's |
| A stale checkpoint offered for restore with `source_retired`, and `network.recover` accepting a changed radio, firmware or an incomplete checkpoint once the person states the old radio is off | left: zeesm reports the stale checkpoint as unavailable and the web UI asks about each change; the core should say whether a restore with `source_retired` works |
| The channel of a new network (always 15), where the web UI picked one away from the other networks in TypeScript | moved into the core: `channel_scan::free_channel`, served as `suggested_channel` in `network.create`'s action discovery, which the web UI's create form starts from; after a scan of the radio, `channel_scan::new_network_channel` takes the scan's best channel by the same rule, which the module's set-up uses |
| The meaning of a neighbour table's relationship codes | moved into the core: `topology::relationship`; the module words what it returns. The web UI keeps its own words by code: they are its translations, and the API's map records carry the code, which only a change of the stored and published record would replace |
| Whether a network's radio can change channel or use Touchlink, read from its capabilities | zeesm's action discovery (`Action::Discover`, the API's `GET /actions`): whether it offers `network.channel.set`, and `network.touchlink.scan`'s availability and reason |
| A scene stored from the lights' current state, with the values it observed | zeesm's `scene.store` with `capture` (`scene_values::current`): each light stores its own state with Store Scene, which the web UI's **Save how they look now** uses too |
| Which endpoints can join a group; the lowest free scene number | left: zeesm has no such function, and none would serve the web UI unchanged: it offers every component for a group and asks the person for a scene's number |
| Words for the map's relationships, the check-up's findings, the channel advice | left: translation into the person's words; the web UI words the same codes itself |
| The conversations that apply to a network, from its capabilities | left: the `setup` list says which conversations a network has at all, while action discovery says whether each runs now (a stopped network's Touchlink is unavailable); the list reads zeesm's capability record, the facts discovery uses |
| A device's maker, product name and model, and its Identify capability | left: translation into HomeSM's device fields from zeesm's catalogue lookup (`vendor::matching`), the lookup `app_interview::automatic_name` makes, which joins maker and product into zeesm's own device name, a name HomeSM does not take; Identify is the rule of `device_signal::identify_endpoint` applied to the interview's endpoints, which the module receives instead of zeesm's descriptor. Green Power devices' names (`green_power::name`) are not used |
| A pasted coordinator backup restored from a file in the data folder | left: `path` is an input of `backup.import_coordinator` as much as an uploaded artifact is; the web UI uploads one because a browser cannot name a file on the gateway, and the same import runs on either |
| A device removed by a leave request, then forgotten; Touchlink's reset then a pairing window; install codes | left: plumbing that runs zeesm's own operations in turn |
| Device firmware updates | zeesm's `device.ota.check`, `network.ota.check` and `device.ota.schedule`, which download, check and send the image; the module names the check that found the version HomeSM asks for and words the outcome ([Firmware updates](#firmware-updates)) |
| A device's values read again when a device that stayed on its network announces itself (a power cut) or comes back online after being offline, at most once a minute per device, and when HomeSM asks | zeesm's `device.refresh`, which the web UI's **Refresh values** runs too ([Reading a device again](#reading-a-device-again)) |
| Whether a device sleeps: on batteries and an end device by its node descriptor | zeesm's `device_signal::sleepy` and `battery::powering`, the rule by which zeesm counts a device as battery-powered and never pings it |
| About how long an update of an image's size takes | zeesm's `ota::transfer_seconds`, from the gateway's block size and rate |
| Reset steps of a model, to bring a device back | left: zeesm's device catalogue has none, so the reconnect conversation says what makes any device join again ([Reconnecting a device](#reconnecting-a-device)) |

## How HomeSM shows it

`hello` says how the module's devices connect (`connects: [zigbee]`), the 32 makers people look for when they add a Zigbee device (`brands`: Aqara, IKEA, Philips Hue, Tuya, Sonoff, Xiaomi, Moes, Lidl, Innr, Ledvance, Osram, Gledopto, Heiman, Schneider Electric, Legrand, Danfoss, Bosch, Sengled, Paulmann, Müller Licht, Zemismart, Third Reality, Develco, Frient, SmartThings, Sinopé, Ubisys, Nous, Namron, Shelly, Salus, Livarno; HomeSM takes at most 40), and its set-up conversations with what each is for. HomeSM's UI then shows:

- **Add a device, Zigbee**, before a network exists: "Set up the Zigbee network", the one conversation whose `purpose` is `network`; once a network runs, a pairing window on it, and with several networks HomeSM asks on which. The window is zeesm's `network.permit_join` for HomeSM's `duration_s` (180 s when it names none): 1 to 254 s, Zigbee's longest window; a longer one is refused (-32602, naming the limit), never opened again. Once zeesm opened it, the operation is `running` with when it ends ("The Zigbee network is open for pairing for 180 s, until 10:03:00 UTC."), and `done` at that time with the number of new devices; a window zeesm closes before (another client, or the network stopped) ends `cancelled` or `failed`.
- **The network's page**, one per network in `health`: its title, its state, its radio with title, detail and state, its channel, and the devices that name it. With `pairing: true`, "Add a device" opens a pairing window on that network (`options.network`); the conversations the network lists under `setup` are buttons, those for adding devices with a plus, and HomeSM starts them with the network's id (`setup.start`'s `network`); and `backup: true` adds HomeSM's own **Back up** button, which makes the home's backup and with it the module's (`backup` below); with `control: true` HomeSM stops, starts and restarts the network ([Stopping and starting a network](#stopping-and-starting-a-network)).
- **Each device's page** names the network it is on: every device reports `network`, the network's id, and says when it joined and left it (below).

### Several networks

The module runs one Zigbee network on each radio set up, as zeesm does: an SMHUB with its two radios, or an SLZB-Ultima3 with its two, can carry two networks, each with its own devices, channel, keys and backup. "Set up the Zigbee network" adds another ("Add another Zigbee network"); the networks already set up keep running.

| | One network | Several |
|---|---|---|
| Its title | "Zigbee network" | "Zigbee network on" and its radio's title, at most 60 characters ("Zigbee network on SMHUB radio 1 (TI CC2652P)"); titles that would be the same are numbered |
| A pairing window | opens on it; `options.network` may name it | opens on the network `options.network` names; without it the request is refused (1003). Each network has its own window: a new window replaces the one open on the same network only |
| A conversation started with `network` | acts on it | acts on that network |
| A conversation started without one | acts on it | first asks **Which Zigbee network?**, offering the networks it applies to (each with its radio, channel, devices and state); where it applies to one, it acts on that one |
| `setup.start`'s or `options.network`'s id the module does not report | refused (-32602, 1003) | refused |
| Diagnostics | the device's network, or the one `options.network` names | the same |
| Backup | its live checkpoint | a live checkpoint of every running network, then one copy of the data folder with every network |

A network is reported, and counts as set up, once it was made, taken over or restored (its settings start it) or zeesm knows its coordinator; a radio the set-up only wrote into the settings to read what it holds is not, and gives way when another network is set up. With several networks the module's `health` detail names the network it is about.

### The network report

`health` lists each network set up:

| Field | Holds |
|---|---|
| `id` | zeesm's network id |
| `type`, `title` | `zigbee`, the network's title (above) |
| `state`, `detail` | `running` (zeesm's `ready` or `degraded`, the latter with its fault), `starting`, `stopped` (with what restores a blank radio; stopped on request, "The network is stopped."; while zeesm stops it, "The network is stopping.") or `failed` (the radio cannot be reached and zeesm keeps trying, or a start HomeSM asked for did not run it, with why) |
| `radios` | one, `coordinator`: its title from the transport, as people know it ("SMHUB radio 1 (TI CC2652P)" for an SMHUB's slot and the chip of its model, "USB radio Sonoff Zigbee 3.0 USB Dongle Plus …" from a `/dev/serial/by-id` name, "Radio on /dev/ttyUSB0", "Network coordinator 192.168.1.40:6638"), the protocol and firmware as its detail ("Z-Stack, firmware …"), and the network's state |
| `channel` | the channel the network runs on |
| `devices` | the devices the module reports on it |
| `pairing`, `backup` | both true: devices join through a pairing window on it, and its keys and devices are in the module's backup |
| `control` | true for a network zeesm has run (it knows its coordinator): HomeSM stops, starts and restarts it ([Stopping and starting a network](#stopping-and-starting-a-network)); left out for one zeesm never ran |
| `map` | true for the same networks: HomeSM reads who hears whom on it ([A network's map](#a-networks-map)) |
| `setup` | the conversations that apply to it: all but `install_code` where the driver takes no install code, `touchlink` where it carries no Touchlink frames, and `channel` where it cannot move a running network |

The radios' titles read the SMHUB board once per start of the application (`ports::radio_title`), not with each report.

### Devices

| Field | Holds |
|---|---|
| `device`, `identifiers` | the IEEE address (`0x000b57fffe8a1c22`; `zigbee_ieee` `00:0b:57:ff:fe:8a:1c:22`) |
| `maker` | the maker from zeesm's device catalogue (`IKEA`), otherwise the Zigbee manufacturer name |
| `model` | the product's name for people: the catalogue definition's description ("TRETAKT smart plug"); without one the device's own model identifier, then the catalogue's product code |
| `model_id` | the device's own Zigbee model identifier, the Basic cluster's modelIdentifier ("TRETAKT Smart plug") |
| `suggested_name` | the product's name ("TRETAKT smart plug") when the catalogue has one; HomeSM names a new device with it once and numbers duplicates itself, and the module keeps no name |
| `versions` | software: the firmware build the interview read |
| `network` | the network's id |
| `joined_at` | when the device last joined its network or joined it again, from zeesm's record (`joined_at`, which survives restarts): the join interview that made its record, or its return after it had left; left out for a device zeesm did not see join |
| `left_at` | when the device left its network (it announced leaving, or confirmed a leave request without rejoining), from zeesm's record, which survives restarts; left out while the device is on its network: zeesm clears it when the device is back, as it records the new `joined_at`. A device that left is `offline` |
| `firmware` | for a device with an OTA Upgrade client cluster: what the module knows of its updates ([Firmware updates](#firmware-updates)); left out for any other device |
| `availability` | `online` once zeesm has heard it; `unknown` while its network starts and until it is heard (so HomeSM does not say it stopped answering, then that it answers again, at every start), and for a device not heard since its network started; `offline` when zeesm says it is not reached, when it left, and while its network is stopped or failed |

The catalogue's product code (Zigbee2MQTT's `model`, `E22x4` for the TRETAKT plug) is not sent: HomeSM's device has no field for a catalogue reference (its identifiers name the device itself, its versions hardware and software, and `description` is HomeSM's own device description), and it is no name for people. The module sends an inventory update whenever `joined_at` or `left_at` changes, so HomeSM shows "Left the network" and "Joined again" while a pairing window is open.

## Set-up conversations

| Id | Title | `purpose` | What it does | zeesm functions |
|---|---|---|---|---|
| `network` | Set up the Zigbee network | `network` | choose the radio, then make, take over or restore a network; finish, start afresh or leave a network it began and did not finish; with networks set up, add another on a radio no network uses, reach a network's radio another way, or restore a network's checkpoint onto its blank radio | the radio search, `network.attach`, `network.create`, `backup.import_coordinator`, `network.recover`, `network.remove`, `network.start` |
| `install_code` | Add a device with an install code | `add` | open the network for one device with its install code | `network.permit_join` with `install_code` |
| `touchlink` | Find devices nearby by Touchlink | `add` | find lights, plugs and remotes held close to the radio; make one blink, reset it, or reset it and add it; reset and add Philips Hue lights by their serial numbers | `network.touchlink.scan`, `.identify`, `.reset`, `.hue_reset`, `network.permit_join` |
| `channel` | Find the best channel | `channel` | measures how busy each channel is at once, then says in one sentence that the channel is good or offers a quieter one ([Finding the best channel](#finding-the-best-channel)) | `network.channel.scan`, `network.channel.set` |
| `radio` | Replace the Zigbee radio | none | move the network onto another radio; a blank one receives its checkpoint | the radio search, `network.recover`, `network.start` |
| `groups` | Zigbee groups | none | list, make, relabel, add or remove members (device endpoints), remove | `group.create`, `group.rename`, `group.members.set`, `group.remove` |
| `scenes` | Scenes stored in the lights | none | a group's scenes stored in its lights: store how the lights are now, recall, store again, remove | `scene.store` (device execution), `scene.recall`, `scene.remove` |
| `bindings` | Bind a remote to lights | none | bind a remote's or switch's On/Off, Level or Color Control commands to a light, plug or group; list and remove them | `binding.set`, `binding.remove` |
| `checkup` | Check the Zigbee network | none | weak links and devices not heard from, as a table, with the network's advice | the `checkup` read, `network.map.scan` |
| `map` | Who is connected to whom | none | each device, the router or coordinator that hears it, how they are related and the link quality | `network.map.scan`, the `topology` read |
| `reconnect` | Reconnect a Zigbee device | `reconnect` | bring back one device that does not answer: the network opens for it, and it joins again as itself | `network.permit_join` |

`purpose` follows HomeSM's contract: `network` sets up a network, `add` adds devices, `reconnect` brings a device back, `channel` finds the network's best channel (HomeSM's network page starts it from its **Find the best channel** button; the purpose is a string, so a core that does not know it shows the conversation as one without a purpose), and the conversations that change a running network otherwise (its radio, groups and the rest) have none; each network lists those that apply to it in `setup`, and each acts on one network ([Several networks](#several-networks)). A Touchlink search answers with a choice whose entries are the found devices' IEEE addresses, the ids they have in this module once they join, and `address` for a Philips Hue light found by its serial number.

Every conversation follows the same rules:

- **It says what it will do before it does it.** A step that changes the network, a device or a group is a choice whose first entry does it ("Move to channel 20", "Reset it and add it", "Remove it"), with the consequence in its text; any other answer goes back.
- **Devices are named by what HomeSM cannot mistake.** zeesm keeps no HomeSM names: a device is its maker and product and the last three bytes of its IEEE address in HomeSM's identifier notation (`IKEA TRETAKT smart plug · 8a:1c:22`), and an endpoint is added where the device has more than one of the kind offered. A group's and a scene's label are zeesm's own, which these conversations set; HomeSM keeps its own names.
- **Texts are plain English and bounded**: device and group labels of at most 120 characters, a step's text at most 900, a table's cells at most 300, within the protocol's 8 columns and 200 rows; numbers are typed cells with units (`percent`, `dbm`) that HomeSM formats.
- **Long work is a progress step** without a percentage (HomeSM shows it as working); its result arrives as `setup.updated`. An answer that arrives meanwhile (HomeSM's "Ask again", or a poll with no input) is answered with the step that follows the work, or for Touchlink and the radio search at once with the progress step as it stands. The radio search and the reading of one radio at every speed stop at once on the answer `{"cancel": true}` or the choice `stop`, letting the ports go: the radios not read yet are "Stopped before it answered" in the list. Touchlink procedures can be stopped: the answer `{"cancel": true}` cancels zeesm's operation, which returns the radio to the network's channel and ends `cancelled` ("It was stopped."). zeesm cannot stop an energy scan, a channel move or a map read once they run.
- **Leaving a conversation.** At a step that waits for the person's answer, the answer `{"cancel": true}` ends the conversation with a `done` step, "Stopped"; nothing more is done.
- **One conversation at a time.** A new `setup.start` ends a conversation that waits for an answer (its dialog was closed), and a working one the core has not polled or answered for two minutes (it was given up); one that is working and followed is answered with 1004, naming it ("the set-up conversation "Set up the Zigbee network" is still working: wait for it, or answer it "Stop""). A conversation left unanswered for 30 minutes ends.
- **A read that failed** ends the conversation with why ("The groups cannot be read now: …"). Touchlink, the channel, groups, scenes, bindings and the map need the network running; the check-up also runs on a stopped network, and so does replacing the radio.

### The network set-up

1. **Choose the Zigbee radio** ([Choosing the radio](#choosing-the-radio)). A radio whose reading identified it (coordinator firmware this module sets a network up on answered, with its protocol, and for a serial radio the speed and flow control it answered at) is connected to at once with those settings. **The radio's settings** is asked for a radio set up by hand, a radio the reading did not identify, and whenever the person chooses **Change the radio's settings**; it is filled with what the reading found or what was tried last.
2. **Connecting to the radio** (progress): the radio goes into the settings as a network that does not start with the module (`configuration.networks.set`), and `network.attach` with `check_only` reads, without writing, what it holds. A radio an earlier set-up only tried gives its settings entry to the new radio.
3. **What should the radio run?** (choice): what the radio holds, then `take_over` (where it holds a network), `new` (where it holds one, its network is erased: `erase_existing`), `restore` (a pasted coordinator backup, once the person states that the old coordinator is off for good) and `settings` (**Change the radio's settings**). `new` asks nothing more: where the radio can measure while no network runs on it (zeesm's `network.channel.scan` is available on the stopped network: EmberZNet, XBee and the host stack), the radio measures how busy each channel is and the network takes the scan's best channel that is as far from the module's other networks as zeesm keeps a new network (`channel_scan::new_network_channel`); otherwise, or when the measurement fails, it takes zeesm's channel for a new network, away from the other networks and between the Wi-Fi channels (`channel_scan::free_channel`), without a word of the measurement. Then `network.create`. The progress step says "The radio measures how busy each channel is, then forms the network on a quiet one." where it measures; the end says the channel: "It runs on channel 25, a quiet one here." or "It runs on channel 20.". Each way ends with the network starting with the module (`autostart`) and running, `done`.
4. **What stopped it** (choice): a step zeesm refused or the radio failed is told in plain words from zeesm's error code (or the code of what left an operation unresolved), zeesm's own message at the end, with the ways on: `settings` where the radio's settings may be what is wrong, `again` (the same settings) and `other` (the list of radios).

| zeesm's code | The step says |
|---|---|
| `coordinator_inspection_failed`, `connection_failed`, `operation_expired`, `interrupted` | **The radio did not answer**: nothing answered as a Zigbee coordinator at the port or address; check that it is plugged in or switched on and can be reached, runs Zigbee coordinator firmware, and that its protocol, speed and flow control are its firmware's (`settings` offered) |
| `coordinator_network_unreadable` | **The radio's network cannot be read**: it holds a network it does not run as its coordinator (router firmware, or a radio that joined another network) |
| `coordinator_erase_failed` | **The radio's network was not erased**; nothing was made |
| `management_busy`, `configuration_in_progress`, `operation_conflict`, `network_transition_conflict`, `check_busy`, `identification_running`, `resource_limit` | **zeesm is busy**: try again in a moment |
| `revision_conflict`, `configuration_changed`, `creation_snapshot_changed`, `attach_snapshot_changed` | **The networks changed meanwhile**: try again |
| `creation_unresolved`, `restore_unresolved` on a network that is not the set-up's own | **The radio is held by an unfinished network**: zeesm changes nothing on that radio until it is finished or removed |
| any other | "… did not succeed", naming the step, with zeesm's words (`settings` offered) |

**A network the set-up began and did not finish.** zeesm pins a creation's plan (its channel, identifiers and key) before it writes to the radio; a creation the radio did not complete stays unresolved (`unknown` with `creation_unresolved`), across restarts, and until it is reconciled zeesm keeps that network's settings as they are (`configuration.networks.set` is refused with `restore_unresolved`) and reads nothing from its radio (`network.attach` is refused with `creation_unresolved`). A restore of a pasted backup the radio could not confirm stays unresolved the same way (`restore_unresolved`). The set-up's own network, one in the settings that does not start with the module and whose coordinator zeesm does not know, is such a network when the operation its record names (`lifecycle_operation`) is a creation or restore left `unknown`. The set-up shows it, in place of any other step, when "Set up the Zigbee network" starts (not when it is started for a network), when the radio's settings would go into its entry, when zeesm refuses to read its radio, and when a creation or restore it ran was not finished:

- **The new Zigbee network was not finished** (choice): the channel and the radio's port or address, why it was not finished ("the radio did not answer", "the radio did not finish forming it, or did not confirm its keys", "zeesm stopped before the radio finished it", "the radio now answers with another address or firmware than when it began"), and that zeesm keeps its channel and keys until it is finished or dropped.
  - `resume`, **Finish making it**: `network.create` with the plan's channel and identifiers, which zeesm reconciles with the plan it kept (on a radio that is still blank it forms the plan; one that holds the plan's network is verified), never with a new key; then the network starts. Not finished again, the same choice comes back with why.
  - `fresh`, **Start a fresh network on this radio**: `network.remove` drops the unfinished network (its settings, records and pinned plan; the radio is not contacted), the radio is read again, and on a blank radio, or one holding the network that creation left (the plan's PAN ID and extended PAN ID), a new network is made at once, on its channel as for `new`, with a new key and, over the left network, `erase_existing`. A radio that holds any other network gives **What should the radio run?**, where only the person decides to erase it.
  - `other`, **Choose another radio**: `network.remove` drops it, the radio is left as it is, and the list of radios follows.
- **The network's restore was not finished** (choice): `fresh` (**Start again on this radio**: dropped, then **What should the radio run?**) and `other`.

Leaving the step (`{"cancel": true}`) keeps the unfinished network; the next "Set up the Zigbee network" offers it again. zeesm refuses a change of the settings that would drop a network whose creation is unfinished, and `network.remove` clears the creation with the network, so no creation outlives its network's settings.

### Reconnecting a device

HomeSM starts `reconnect` from the page of a device that does not answer, with `setup.start`'s `device`. `hello` lists it once, without `networks`: it applies to the devices of every network, and each network lists it in its `setup` too.

1. Without `device` it is an `error` step; a device the module does not know is 1001. A device that answers (`online`) ends it at once: `done` ("“TRETAKT smart plug” answers") naming it. While the device's network does not run it is an `error` step, and while a pairing window is open on the network (HomeSM's, or one zeesm's record of the network shows) it is 1004.
2. The module watches for the device first, then opens the device's network for joining once with `network.permit_join` for 254 s, Zigbee's longest permit to join, and answers a `progress` step, "Waiting for “TRETAKT smart plug”": "Switch it off at the wall and on again" for a device on mains power, "Take its battery out and put it back" for one on batteries (zeesm's device catalogue holds no reset steps of models), and how long the network stays open for it, to the nearest minute. That time is told again as `setup.updated` once a minute.
3. **The same device joins again**: it comes back online, by its IEEE address (zeesm's `resource.rejoined`, or its record back online): it is the same device with the same id, interview, groups and bindings, reported `online` with `joined_at` and without `left_at` by zeesm's record. The module reads its values again as for `device.refresh`, closes the network (`network.permit_join` for 0 s) and sends `done`, "“TRETAKT smart plug” is back", whose `device` is its id.
4. **Another device joins** in that time, one new to the network: once zeesm has interviewed it and the module reported it (`inventory.changed`), the network is closed and `done` ("Another device joined") names the new device, for HomeSM to offer it in the old one's place.
5. **The time runs out**: the permit to join has ended by itself, and the module sends a `choice`, "“TRETAKT smart plug” did not come back", with `again` ("Open again": the network opens for it for another 254 s, only when the person chooses it) and `stop` (`done` without `device`).

`{"cancel": true}` or the choice `stop` while it waits closes the network and ends it with `done`, "Stopped".

### Finding the best channel

A conversation for people who know nothing of radio: no table, figures or questions beyond one decision.

1. **Finding the best channel** (progress), at once: "Measuring how busy each channel is. This takes a few seconds." (`network.channel.scan` at its default duration, about 2.2 s for all sixteen channels; the network leaves its channel meanwhile).
2. It ends in one sentence, by zeesm's recommendation and levels:
   - the channel the network runs on is zeesm's recommendation, or zeesm measures it quiet: **Channel 20 is a good channel** (done), "Nothing to change.";
   - otherwise **Channel 25 is quieter than channel 20** (choice; "Channel 25 suits the network better than channel 20" where zeesm advises a channel it did not measure quieter, as it advises against channel 26), "Moving takes about a minute, and your devices follow by themselves.", with `move` (**Move to channel 25**) and `keep` (**Not now**, which ends "The network stays on channel 20");
   - a measurement that failed, or gave no readings: **The channels could not be measured** (error), "Nothing was changed. Go back to try again."; going back measures again.
3. `move`: **Moving to channel 25** (progress), `network.channel.set`, then **Your network now runs on channel 25** (done), "Devices that sleep follow when they next wake.", or **The channel was not changed** (error), "The network stays on channel 20. Go back to try again.", whose way back measures again.

A radio whose driver cannot move a running network ends at once: "This network cannot change its channel". zeesm's own words of a failure go to the module's log, not to the person.

### Touchlink

1. **Find devices nearby by Touchlink** (choice): within about 10 cm, also devices of another network; the radio leaves the network's channel for about ten seconds. `scan`, or `address` for a Hue light by its serial number.
2. **Looking for Touchlink devices** (progress, can be stopped): `network.touchlink.scan`.
3. **Devices found by Touchlink** (choice with a table: Device, Channel, Signal, Network as a status: this network, none (factory new), another network). Each entry's id is the device's IEEE address; then `scan` and `address`.
4. A device (choice): `identify` ("It blinks for ten seconds"), `add` (not for a device of this network), `reset`, `back`.
5. `add` and `reset` ask first. Adding resets the device to factory settings (`network.touchlink.reset`, which needs the network's revision as zeesm's dangerous actions do), then opens the network for 180 s (`network.permit_join`); HomeSM's dialog then shows the devices that joined. A reset after which the device did not answer as factory new says so.
6. `address`: a form for up to 16 serial numbers of six hexadecimal characters, then `network.touchlink.hue_reset` (every channel, about 16 s, can be stopped) and the same 180 s window.

### Zigbee groups

1. **Zigbee groups** (choice with a table: Group, Zigbee group, Members, State). Entries `group:<id>` and `create`.
2. **Make a Zigbee group** (form): a label (`Group <n>` unless changed) and a yes-or-no field per endpoint that can join: one that switches and serves the Groups cluster (or switches where the interview listed no clusters), at most 64 offered, 1 to 32 chosen. Then **Make the group "…"?** and `group.create`.
3. A group (choice with a table of its members and whether each confirmed): `add`, `drop` (each a form of the endpoints, then a confirmation and `group.members.set`), `rename` (zeesm's label, `group.rename` at the group's revision), `remove` (its members leave it, and bindings to it and scenes stored for it go too: `group.remove` with `detach`), `back`.

Each change returns to the list with what happened in its text.

### Scenes stored in the lights

1. **Scenes stored in the lights** (choice): the network's groups, each with its number of scenes; a network without a group says to make one first.
2. A group's scenes (choice with a table: Scene, Number, Lights, State): `scene:<id>`, `store` (a new scene), `back`.
3. `store`: a form with the label and the scene number (the lowest free one, 1 to 255), then **Store "…" in n light(s)?**. `scene.store` with `execution: device`, the group, the number and `capture`: each light stores its own state as it is now with Store Scene, and zeesm records what each stored ([storing rules](network-management.md#groups-bindings-and-scenes)); a group none of whose lights reported anything yet is refused with zeesm's reason.
4. A scene (choice): `recall` (`scene.recall`), `store` (the lights as they are now into the same scene), `remove` (asks first; `scene.remove`), `back`.

A recalled scene sets every light of the group at once, also from a remote bound to the group, without HomeSM.

### Bindings

1. **Bindings** (choice with a table: From, Sends, To, State) of the bindings to a light, plug or group; those to the coordinator, which carry reports, are left out. Entries `bind` and `binding:<id>` (remove it, after a yes).
2. **Which remote or switch?** (choice): the controllers of zeesm's direct control (the `direct-control` collection, `direct_control::query`): endpoints that send On/Off, with Level Control and Color Control where they send them; devices that send only to the coordinator (an SNZB-01P) and devices that left are not offered.
3. **Bind … to what?** (choice): from that controller's direct-control view, the groups whose lights it reaches, then the lights and plugs that take On/Off, the controller's own endpoints left out.
4. **What should it send?** (form): a yes-or-no field for each cluster both ends have, as the view lists them (a group takes what the controller sends).
5. **Bind … to …?** (choice): a battery remote must be awake, so the text says to press a button just before. Then `binding.set` for each cluster; the list says what was bound or which failed.

### The check-up

**The network's check-up** (choice with a table: Device, What was found as a status, Link quality, Signal). Rows come from zeesm's check-up of the network (`checkup`): devices offline now ("Not heard from: offline"), devices that went offline at least three times since the module started, weak links (zeesm's shared signal rating, with LQI and dBm) and devices no router lists in the network map, each marked as zeesm rates it (a finding that needs attention is a warning, a tip is fine); the text gives zeesm's counts of findings that need attention and of tips. The module adds the devices not heard from since the network started, a finding zeesm's check-up does not have. The text adds the network-wide advice: a router carrying three or more battery devices alone, too few routers for the battery devices, a missing or week-old map, a network that is not running. Entries: `map` ("Read the network map, then check again", where the map is missing or old; `network.map.scan` sends neighbour-table requests and changes nothing), `again`, `done`.

### Who is connected to whom

1. **Who is connected to whom** (choice): `scan` reads the map now; `show` shows the one read before, when there is one.
2. **Reading the network map** (progress): `network.map.scan`, then the `topology` pages.
3. **Who is connected to whom** (done with a table: Device, Role, Is the, Of, Link quality): one row per neighbour-table entry, "The coordinator is the parent of IKEA … · 8a:1c:22, link quality 220". The text gives when it was read, how many routers answered with how many links, and which did not answer; at most 200 links are shown.

### Replacing the radio

1. **Replace the Zigbee radio** (choice): the radio the network runs on, and that devices stay paired while the old radio must not run the network afterwards. `choose` or `keep`.
2. The radio, as in the network set-up: the search, then **The new radio's settings** where the reading did not identify the radio. The radio the network runs on, and the radio of any other network, are refused.
3. **Move the network to the new radio?** (choice): switch the old radio off for good, or unplug it, first. `move`, `settings` (**Change the new radio's settings**, the form filled with the radio's) or `back`.
4. **Moving the network** (progress): `network.stop` stops the network, which saves its checkpoint from the old radio; `configuration.networks.set` names the new radio in its settings, the other networks' staying and running; `network.start` starts it. Where the new radio holds the same network it runs on it; where it is blank, `network.recover` with `source_retired` puts the checkpoint onto it with every counter raised (accepting another radio address or firmware as the network set-up does), and the network starts. A radio that holds another network, or that cannot be reached, gives an error step, and the settings name the old radio again.

The network set-up's own `reach` (the same radio at another port or address) and `restore_checkpoint` (the radio was replaced while the module was stopped) remain.

### Setting up another network

"Set up the Zigbee network" started while networks are set up begins with **The Zigbee network is set up** (with several, **The Zigbee networks are set up**; for one whose radio is blank, **The radio holds no network**): each network's channel and radio, then `restore_checkpoint` (where a network's radio is blank), `add` ("Add another Zigbee network"), `reach` and `keep`. Started for one network (`network`), it concerns that network alone.

- `add` searches for radios as for the first network. The radios the networks use are listed as "Used by the Zigbee network …" and not offered, and typed by hand they are refused ("This radio is used by the Zigbee network …: choose another radio."). On the radio chosen the person makes a new network, takes over the one it holds or restores one from a backup; the settings keep the other networks and add this one.
- `reach` and `restore_checkpoint` concern one network: the only one, or the one the person chooses (**Which Zigbee network?**).

## Stopping and starting a network

HomeSM stops a network to free its radio for a while and starts it again, or restarts one, with `operation.start` of the kind `network_stop`, `network_start` or `network_restart` and the network's id as `options.network` (`src/homesm/control.rs`). A module with one network takes it without `options.network`; with several, a request without it is 1003. Every network zeesm has run reports `control: true`; one zeesm never ran (it does not know its coordinator) has no `control` and its requests are 1002: it holds nothing of its radio while it does not run, it starts with the module, and the network set-up reaches its radio.

| Asked | zeesm's operations | Ends `done` |
|---|---|---|
| `network_stop` | `network.settings.set` with `autostart: false` (the network no longer starts with the module), then `network.stop`, which closes pairing, lets the radio's queue drain, saves the network's checkpoint and closes the radio's port | once the network is `stopped` and no checkpoint capture holds its radio any more (a capture the stop continues after it, at most two minutes): "The Zigbee network is stopped and stays stopped until it is started; its radio is free." |
| `network_start` | `network.settings.set` with `autostart: true`, then `network.start` | once it is `running`: "The Zigbee network is running." |
| `network_restart` | `network.settings.set` with `autostart: true`, then `network.restart`; for a stopped network `network.start` | once it is `running` |

The settings change is made only where the network's `autostart` is not as asked already. A network already as asked ends `done` at once ("The Zigbee network was stopped already.", "The Zigbee network runs already."). Meanwhile the operation is `running` ("Stopping the Zigbee network.") and `health.changed` follows the network: `stopped` while zeesm stops it, `starting` while it starts. Each step is submitted at the network's revision as zeesm holds it then.

It is refused with 1001 for a network the module does not report, 1002 for one without `control`, and 1004 while another stop, start or restart works on the network, while a set-up conversation is working on it (one started for it, or for no network, which may act on any), or while zeesm refuses the step for now: a network starting or stopping, or configuration work (zeesm changes no network's settings meanwhile, and at the module's start it inspects each network's radio for at most 30 s). `operation.cancel` of a stop, start or restart is 1004: it goes on until it ends.

It ends `failed` with why in plain words, zeesm's own at the end: "The radio did not answer, so the Zigbee network did not start: check that it is plugged in or switched on, can be reached, and runs Zigbee coordinator firmware." (zeesm's `network_start_timeout`, `coordinator_inspection_failed`, `connection_failed`, `operation_expired`), "The radio holds no Zigbee network: the set-up "Set up the Zigbee network" restores the network onto it." (`blank_radio`, `no_saved_network`), "The radio runs another Zigbee network now, so the Zigbee network did not start on it." (`coordinator_identity_mismatch`, `radio_changed`), otherwise "The Zigbee network did not start." or "did not stop."; a network that is not as asked 180 s after zeesm's operations ended fails too. A start or restart that failed leaves the network `failed` with the same detail until it runs, or HomeSM stops or starts it again.

**A stopped network stays stopped.** Its settings say it does not start with the module (`autostart = false` in `zeesm.toml`), so it stays stopped when the module or the machine starts again, until HomeSM starts or restarts it, or a set-up conversation starts it (reaching its radio another way, replacing its radio, restoring its checkpoint), which makes it start with the module again. The role saves no network to disk ([saved networks](network-management.md#saved-networks)): a stopped network keeps its settings entry, devices, keys, groups, bindings and scenes, and starting it brings them back as they were. A network stopped on request does not make the module `degraded`.

While it is stopped:

- zeesm holds nothing of its radio: no session, reconnection or checkpoint capture, so another program may open the port;
- its devices are `offline` and their values `unavailable`;
- commands to its devices, a pairing window on it, `device.refresh` and firmware checks and updates of its devices are 1006; the check-up and the replacement of its radio still run;
- a stop interrupts what ran on it: a pairing window ends `failed` ("The network stopped; the pairing window closed early."), and a firmware update zeesm was sending ends with zeesm's outcome, while one zeesm keeps scheduled starts once the network runs again within its window.

When it starts, zeesm inspects its radio as at any start ([automatic startup recovery](backup-format.md#automatic-startup-recovery)): a radio left blank meanwhile receives the checkpoint the stop saved where zeesm's recovery policy allows it, and otherwise ends the start `failed`, as does a radio that holds another network now.

## A network's map

HomeSM's Plan page draws who hears whom on a network: `operation.start` with `network_map` and the network's id in `options.network` (`src/homesm/map.rs`).

1. The module refuses a network it does not have (1001), one whose coordinator zeesm does not know (1002), one that does not run (1006), and a second map of a network while one is read (1004).
2. It answers `accepted` and reports the operation `running`, then reads the map in a task of its own: zeesm's `network.map.scan` (the coordinator and every router give their neighbour tables, within two minutes), then the `topology` pages, as the conversation "Who is connected to whom" does.
3. It ends `done` with `map`: each neighbour-table entry a link from the device that gave the table to the neighbour it lists, the coordinator as the network's radio (`{"radio": "coordinator"}`) and every other device by its IEEE address (`{"device": "0x000b57fffe8a1c22"}`), with its link quality (`lqi`) and the neighbour's relation in HomeSM's words (`parent`, `child`, `sibling`, `none`, `previous_child`; zeesm's unauthenticated child has none); `read_at` is when zeesm completed the map, and `truncated` says a router did not answer, zeesm cut the scan short, or there were more than 2,000 links. A scan zeesm refused or that failed ends `failed` with why.

The module keeps no map of its own: zeesm's topology holds the last one, and HomeSM keeps what it was sent.

## Reading a device again

`hello` offers `refresh`, and `device.refresh` reads a device's values again with zeesm's `device.refresh`, whose answers arrive as readings as reports do:

- a device that is awake (mains powered, or a router on batteries) is asked at once and the module answers `{}`; zeesm reads one device at most once every 10 s, and a second request within that time is answered `{}` too, since the read just made counts;
- a sleepy end device (on batteries, and an end device by its node descriptor or without one: `device_signal::sleepy`) is 1002: it reports when it wakes up;
- 1006 while the device's network is not running, 1001 for a device the module does not know.

The module also reads a device again by itself, at most once a minute per device, when it comes back online or announces itself after a power cut.

## Firmware updates

`hello` offers `firmware`. Every device with an OTA Upgrade client cluster (an output cluster 0x0019 of its interview) carries `firmware`, as HomeSM's module protocol has it:

| `firmware` | Holds |
|---|---|
| `installed` | the image file version the device's OTA client runs, as zeesm knows it (`0x` and eight hex digits, `0x01000005`): from the device's own Query Next Image, a check's read of its OTA client attributes, an update zeesm confirmed, or the read below; `versions.software` stays the software build people recognise |
| `update` | the newest image a check found, newer than `installed`: its `version` in the same form, `size` when the source publishes one, `notes_url` when the source names release notes at an `https://` address, `duration_s` from its size at zeesm's block rate (`ota::transfer_seconds`: 48-byte blocks, five a second), `sleepy` for a sleepy end device, `keep_powered` for a device on mains power |
| `checked_at` | when a check last looked the device up |
| `updating` | while an update HomeSM started runs: its `op` and the `version` it installs |

When the module first sees a device with an OTA client (its interview lists the output cluster 0x0019) whose version zeesm does not know, it asks zeesm to read it (`Action::ReadOtaVersion`): the client's current file version, manufacturer and image type (attributes 0x0002, 0x0007 and 0x0008). A device that stays awake (on mains power, or a router) is read once its network runs; one that sleeps (an end device on batteries, `device_signal::sleepy`) is read when zeesm next hears it, any frame from it (a report, a button press, a check-in, an announcement), because it is awake right then and its parent holds a request for it only briefly. A read the device did not answer is tried again the next time it is heard, at most 3 reads per device in zeesm's run; a device heard more than 7 s before its read's turn came waits for its next frame without that read counting. Reads go one device at a time per network through the ordinary radio queue, each within 10 s, only while the device has not left; nothing is polled. The version arrives as the device's next `inventory.changed`, as does every version zeesm learns later (`App::ota_identities`: the device's Query Next Image, a check's read, an update). A device that never answers reports `installed` once it asks for an image by itself or a check reads it.

The update sources are zeesm's: the OTA files in the module's `firmware/` folder, and any index the settings name (none in the settings the module writes). A source is read only while a check runs. A device that asks for a newer image by itself (Query Next Image) is answered by zeesm with "no image available" and is not reported: zeesm looks images up only when a check runs.

**`firmware.check`** is answered `accepted` and runs one look-up at a time, as zeesm runs one firmware check at a time; a second is 1004, as is one while zeesm runs a check for another client.

- With `device`: zeesm's `device.ota.check` of the device (1002 for a device without an OTA Upgrade client, 1006 while its network does not run). The device gets `checked_at`, `installed` and the image found, which names this check.
- Without `device`: zeesm's `network.ota.check` of each running network in turn (1006 when none runs). Each device with an OTA client on the network gets `checked_at`; a listed device its `installed` (`from`) and the image found; an unlisted one has no update where the check could tell for every device (none unknown, the list not cut), and keeps what it had otherwise. A network check names no check that an install can use.
- The check ends `done` with "23 devices looked up; 2 updates found.", or `failed` with why when a look-up did not finish or no source could be read (the folder is missing, an index cannot be reached).

**`operation.start`, kind `firmware_update`,** with `device` and `options.version`, installs that version. It is refused with 1001 for a device the module does not know, 1002 for one without an OTA Upgrade client, 1003 without `options.version` or when the device's `update` is not that version, 1004 while the device is updated already and 1006 while its network does not run. Otherwise it is answered `accepted`, the device reports `updating`, and:

1. An offer a network check found is looked up again for the device first (`device.ota.check`): an install names a single-device check, which carries the image's address and digest. When that look-up finds another version, or none, the update `failed` with what it found.
2. zeesm's `device.ota.schedule` keeps the update with a window from now for zeesm's longest update (4 hours): zeesm starts it once the network is ready and no other update runs on it, and its window's end is the update's deadline. The update is `queued` meanwhile: "Waiting for the device to wake up; it fetches the update then." for a sleepy device, "Waiting for its turn: one update runs on a network at a time." otherwise.
3. The `device.ota.update` zeesm starts from the schedule (its `result.scheduled.check_id`) is followed: `queued` while a sleepy device has not asked for the image yet, `running` with the transfer's whole per cent at most once a second (99 at most while blocks are sent), 100 while the device installs it and restarts ("The device installs the update and restarts.").
4. It ends `done` ("The device runs firmware 0x01000005 now.") once zeesm confirmed the new file version, which the device then reports as `installed`, without that `update`; its new `versions.software` follows from the re-interview zeesm runs after an update. `failed` carries zeesm's reason in its words (a digest that did not match, the device refused the image, it did not come back in time); `unknown` when zeesm cannot tell how far a transfer got that its deadline cut; a window that closed before the update could start ends `failed` with zeesm's `schedule_missed` reason.

`operation.cancel` stops an update that waits (the look-up's result is kept and nothing is scheduled; a schedule is removed with `device.ota.unschedule`) or that zeesm sends (zeesm's cancellation); both end `cancelled`. One the device installs already is 1004 and goes on. An update zeesm started just as HomeSM cancelled it is stopped once the module sees it.

The updates HomeSM started that zeesm keeps scheduled are written to `firmware-updates.json` in the data folder. After the module starts again, each one zeesm still keeps scheduled with the same check is followed again: the device reports `updating` with the same `op`. An update zeesm was sending when the module stopped does not carry on (the process that sent it ended), and the device is reported without `updating`, which ends the operation in HomeSM's core.

## Choosing the radio

The network set-up (`src/homesm/setup.rs`), and the radio's replacement, start with **Choose the Zigbee radio**: a progress step "Looking for Zigbee radios" while the module searches (`src/homesm/search.rs`), then, as `setup.updated`, a choice step with a table of every radio found. Nothing is written to any radio, and nothing is configured from a finding until the person chooses the radio.

The search is zeesm's own, called with the options zeesm's coordinator form uses for its **Found coordinators**:

1. **The coordinator search** (`coordinator_discovery::search`, [coordinator discovery](wire-contracts.md#coordinator-discovery)): network coordinators that announce themselves by multicast DNS, with the model and radios their SMLIGHT information page reports; USB serial adapters with their USB identity (never an LTE modem's ports); and an SMHUB's own radios by its device tree, "SMHUB radio 1", "SMHUB radio 2" and, where one is fitted, "SMHUB add-on radio", each with the chip of the model the hub's boot record names, never a Z-Wave chip, the system console or a Bluetooth chip. The module's networks are the configured coordinators: the search recognises their radios by port, address, MAC address or USB identity.
2. **The firmware reading** (`radio_sweep::plan` and `radio_sweep::read` with `Sweep::Quick`, [radio firmware check](wire-contracts.md#radio-firmware-check)): every radio found is read for the firmware it runs, at most four at a time, network coordinators and USB radios of known kinds at once, each within 30 s (`radio_sweep::QUICK_LIMIT`). A network radio is identified once, the driver its adapter reports or its preset's first; a serial radio is asked its chip's protocol at its model's speed (115,200 baud unless the model says another) with its two most common flow controls, a radio of unknown kind the two most common protocols at 115,200 baud. A serial radio that did not answer is listed as "Did not answer when asked …" with the choice **Ask … at every speed** ("takes up to n minutes", from its steps' limits): that radio alone is then asked its protocol at each speed and flow control, the protocols its chip may also run, then its text console, until one answers (`Sweep::Full`, as zeesm's web UI reads every radio), shown as a progress step "Step x of y: EmberZNet at 460800 baud, hardware flow control" with a **Stop** choice, then the list again with what it found. USB devices of unknown kind are read only after **Also read the firmware of USB devices of unknown kind**, since a device that is no coordinator receives the requests too. A serial port another program is seen holding is not opened.

A serial radio offered without an ok verdict, such as a radio without coordinator firmware on an SMHUB's slot, can be left out with **Leave … out**: the module keeps its port in `left-out-radios.json` in its data folder (at most 16 ports), and no search opens or asks it again. It stays listed, "Left out: it is not asked when HomeSM searches", not offered, with **Ask … again**, which takes it off that list and searches anew.

The radios of the module's networks are not read and are not offered: they are listed first, "Used by the Zigbee network …", with the firmware the network runs on them. Reaching a network's radio another way, that network's own radio is listed as "The radio this Zigbee network uses" and stays offered, also where the search recognises the coordinator at a new address. A network coordinator with several radios carries one network per radio here, where zeesm configures it as one coordinator: its radio at the port a network uses is that network's, and its other radios are read and offered as new ones.

The table has the four columns that help to choose; each radio's choice under it names the serial port or the coordinator's address and port, what it is and what answered.

| Column | Holds |
|---|---|
| Radio | the radio's title: an SMHUB's slot, a USB adapter's product, a network coordinator's model (with the radio's chip where it has several), or the network's radio |
| What it is | the chips, or the adapter's maker and USB identity |
| Firmware | the firmware's name and version with the Zigbee generation it runs ("Z-Stack 3.x.0 build 20250321 (2.7.1), Zigbee 3.0"; "Zigbee 3.0, Zigbee 4.0" or "Zigbee PRO, before Zigbee 3.0") |
| Result (`result`) | the verdict as a status, with what was found in words |

| Status | When |
|---|---|
| ok | coordinator firmware answered that this module sets a network up on (Z-Stack, EmberZNet, deCONZ, XBee or ESP Zigbee), with the speed and flow control it answered at: "Zigbee coordinator firmware Z-Stack 3.x.0 … at 460800 baud, hardware flow control: Z-Stack" |
| warning | something answered that no network of this module runs on (an OpenThread RCP, a version zeesm cannot run, firmware for a driver this build lacks, a bootloader, a command line); another program holds the port ("In use by another program (node): not opened"); a USB device of unknown kind that was not read; a network's radio; a radio left out of the searches |
| failed | nothing answered ("No Zigbee coordinator firmware answered in 9 tries (Z-Stack at 115200 to 921600 baud, each with every flow control it can use, then its text console)"), the radio could not be reached ("Nothing answers at that address and port" for a network coordinator whose port refuses or ignores the connection, "The port could not be opened" for a serial port), or its reading was refused |

Every radio found is offered except the radios of other networks. A radio whose reading identified it (an ok verdict from a reading: its protocol, and for a serial radio the speed and flow control it answered at) goes straight to connecting with those settings ([The network set-up](#the-network-set-up)); any other goes to **The radio's settings**: for a serial port `port`, `protocol` (the protocols this build sets up a network on, named plainly: "Z-Stack (Texas Instruments radios)", "EmberZNet (Silicon Labs radios)", and where built "deCONZ (ConBee and RaspBee)", "XBee (Digi XBee 3)", "ESP Zigbee (Espressif radios)"), `speed` (115200, 230400, 460800, 921600 or "Another speed" with `other_speed`: 9600, 19200, 38400, 57600, 1000000 or 2000000) and `flow_control` ("None", "Hardware (RTS/CTS)", "Software (XON/XOFF)", which needs EmberZNet or XBee); for a network coordinator `address`, `port`, `protocol`. The form is filled with what the reading found: the protocol, speed and flow control that answered (zeesm's `ember` driver is set up as EmberZNet), or the protocol its chip or adapter suggests at 115,200 baud; the person may change each. "Set up a serial port by hand" and "Set up a network coordinator by hand" give the same forms empty. "A network coordinator at an address" looks the address up as zeesm's form does and reads its radios; "Search again" searches anew.

An SMHUB's own radio runs as zeesm's SMHUB connection presets set it up (`ui/src/coordinatorModels.json`, the preset radio at the slot's serial path, which zeesm configures without flow control): radio 1 (`/dev/ttyS1`, a TI chip with Z-Stack) and radio 2 (`/dev/ttyS2`, a Silicon Labs EFR32 with EmberZNet) at 115,200 baud without flow control. Its settings take the protocol and speed that answered, the preset's speed where nothing answered, and never flow control. The quick reading asks a TI radio Z-Stack without flow control first, then with hardware flow control, and an EFR32 EmberZNet with software, then hardware flow control, and the first flow control the radio answers at ends its reading; the slots' UARTs have RTS and CTS wired, so a radio that missed the first question can answer the second with hardware flow control, which its firmware does not use and with which Z-Stack may stop answering. The slot's preset therefore decides the flow control.

Each identification has the radio check's limits (a Z-Stack step 2 s, an EmberZNet step 4 s, a Spinel step 3 s, a network radio's identification of every driver 8 s for its first driver and the EmberZNet link reset, 3 s for each other), and network discovery its own (1.2 s of multicast DNS answers, 0.6 s more for missing records, 2 s per information page, 32 coordinators); a quick reading of one radio ends after 30 s whatever its steps. By those limits a silent TI radio's quick reading takes 2 steps and about 4 s, a silent Silicon Labs radio's 2 steps and about 8 s, and a silent network coordinator about 19 s; the radios are read side by side, so on an SMHUB whose radios answer nothing the search takes about half a minute. Asked at every speed, in the module build (Z-Stack and EmberZNet), a silent TI radio takes 9 steps and about 18 s, a silent Silicon Labs radio 13 steps and about 50 s.

## Data folder

| Path | Holds |
|---|---|
| `zeesm.toml` | the settings the role writes: each network with its radio (`backend`, `transport`, serial options) and, for a network HomeSM stopped, `autostart = false`; `data_dir`, no firmware index sources and the `firmware/` folder as the local update source |
| `zeesm/` | the application's data directory: `zeesm.sqlite` with the networks, their coordinator checkpoints and keys, the device interviews |
| `module.lock` | held while the role runs; a second process is refused |
| `left-out-radios.json` | the serial ports the person left out of the radio searches (`{"radios": ["serial:/dev/ttyS2"]}`), written when one is left out or asked again |
| `firmware/` | OTA files a firmware check offers to the devices whose manufacturer, image type and hardware they fit; the module creates it empty |
| `firmware-updates.json` | the firmware updates HomeSM started that zeesm keeps scheduled (`{"updates": [{"op", "device", "version", "check"}]}`), followed again after a restart |

The role writes no names, rooms or rights. The application keeps its automatic device names internally; nobody can rename a device, since no API runs.

## Backup

`backup` answers HomeSM's backup of the home, which HomeSM's **Back up** button on a network's page makes at once. It never stops a network. It is zeesm's [live copy](backup-format.md#live-copy-of-the-gateways-data) into the folder HomeSM names: a live coordinator capture of every running network first where the radio supports one (EmberZNet), waiting at most 40 s for them all, then `zeesm.toml`, the database through `VACUUM INTO` and the other files of `zeesm/` (staged transfers left out), with every network; while the application does not run, the data folder as it is. The checkpoint of each network in the copy is its live capture, or for Z-Stack the capture of the network's last orderly stop. On a new machine whose radio is blank, the set-up conversation restores it with `network.recover` and `source_retired: true` once the person states that the old radio is off: every outgoing counter is raised by the time since the capture ([Restoring a checkpoint the network ran on after](backup-format.md#restoring-a-checkpoint-the-network-ran-on-after)). A checkpoint about 49 days old can no longer be raised: a Z-Stack network's checkpoint is refreshed each time the module stops in order (a restart or update).

## Memory

Measured on 2026-11-08 at `be77ba64`: the `x86_64-unknown-linux-musl` module build (`--profile module`, 23,405,936 bytes) started with `--memory-mib 48` by `memory_with_a_core_connected` (`ZEESM_NETWORKS`, `ZEESM_DEVICES`), acting as the HomeSM core, against the generic emulator, one per network, in `homesm-build:1` on the Docker VM with nothing else building or testing. Each case: the module starts, the core subscribes and waits until every device is online (the warm-up: 0.1 to 0.2 s), takes both snapshots, sends a command, asks for a backup (with a live checkpoint of each network), waits 5 s and reads `/proc/<pid>/status` once. One repetition per case; elapsed time on a monotonic clock around the whole case (setup, warm-up, the 5 s wait, the reading and teardown).

| Case | Devices | Elapsed | Peak resident (VmHWM) | Anonymous resident (RssAnon) | Program mapped (RssFile) | Data segment (VmData) |
|---|---|---|---|---|---|---|
| one network | 200 | 6.0 s | 22.3 MiB (22,788 kB) | 7.0 MiB (7,200 kB) | 15.2 MiB | 15.5 MiB |
| two networks of 100 | 200 | 6.4 s | 22.3 MiB (22,880 kB) | 7.1 MiB (7,292 kB) | 15.2 MiB | 15.6 MiB |
| two networks of 200 | 400 | 6.7 s | 27.0 MiB (27,692 kB) | 11.2 MiB (11,480 kB) | 15.3 MiB | 19.7 MiB |

The three cases took 19.1 s together; the build measured had taken 361 s before them. A second network with the same devices in all cost 92 kB of anonymous memory; memory follows the devices, about 21 kB per device here (11,480 − 7,292 kB for 200 more). Every case ran 5 threads. Not measured: the 50- and 1,000-device cases, CPU, more than one repetition, and the riscv64 build on an SMHUB with two radios.

### On a hub

Two things keep the module small, both since 30 December 2026:

- **The start's program pages go.** The role has no listening API that ends its start-up, so it releases the program pages 30 s after its start, and again after each network that starts later ([program pages after start-up](decisions.md)). The SMHUB's kernel has no `/proc/self/smaps`; there the program's own headers name the segments that are never written.
- **A device's record is kept as text.** The module holds zeesm's record of every device to translate it again when something changes. As a tree of JSON values it took about 65 kB a device, because each device repeats its capabilities' descriptions; as text it takes a fraction and is parsed when it is needed. What is asked often (network, revision, whether it runs on batteries) is read once. The history of changes gives back its buffer after a burst, as when the devices are first read.

Measured that day on an SMHUB Premium (SG2000, kernel 6.18.17), the RISC-V `--profile module` build started by HomeSM's core with its cap of 48 MiB, against a simulated home (climate sensors, plugs, lights, a relay and a motion sensor, played by an emulator build whose workload is not in this repository), one reading per case, in kB of 1,024 bytes:

| Devices | Before: resident / own (RssAnon) | After: resident / own (RssAnon) |
|---|---|---|
| 54 | 24,296 / 9,236 | 14,440 / 5,400 |
| 200 | 40,084 / 25,636 | 23,296 / 10,828 |
| 300 | ended at its cap and was started again | 26,712 / not noted |
| 400 | ended at its cap again and again | 29,644 / not noted |

Before, a real workload reached the cap near 300 devices, although the emulator's devices with one value each (the table above) fit with 400. Not measured on a hub: more than 400 devices, real devices, and CPU.

The same simulated home on a PC, the x86-64 musl module build under the same cap: 500, 600, 700 and 800 devices ran (data segment 27,828, 29,180, 34,168 and 35,592 kB shortly after the load); with 1,000 the module ended at its cap in both runs. The limit of 1,000 devices therefore holds under 48 MiB only for devices with few values.

## Builds

The module links HomeSM's crates, whose `rust-version` is 1.99, zeesm's own MSRV; development (`rust-toolchain.toml`) and both of zeesm's build images use Rust 1.99.1. The module is built in HomeSM's builder image, `homesm-build:4`, and every release build of standalone zeesm in zeesm's own, `zeesm-release-builder:1.99.1` from `packaging/Dockerfile.release`, both with zig 0.13.0 and cargo-zigbuild 0.24.1. HomeSM's crates, its builder image and the build of a module are the copies in `homesm-kit/` ([Building](building.md#sources)).

The programs HomeSM ships as its Zigbee module, size-optimized (`--profile module`: the release profile at `opt-level = "s"` with fat LTO) with the two radio drivers of the hubs and of SLZB coordinators (`tools/module.conf`), for one target or, without one, for every machine HomeSM runs on:

```sh
sh homesm-kit/packaging/build-image.sh
sh homesm-kit/packaging/module.sh out/module <target>
```

While developing, `--profile module-dev` builds the same program with thin link-time optimization over 16 codegen units, which links in parallel; it is a little larger and slower, so packages and every measurement use `module`. The script takes it as `MODULE_PROFILE=module-dev`.

| Target | HomeSM's `packaging/dist.sh` takes it from `out/zeesm/` as | Measured size |
|---|---|---|
| `riscv64gc-unknown-linux-musl` (SMHUB) | `zeesm.riscv64`, installed as `/opt/homesm/bin/zeesm` in HomeSM's hub package | 20,507,928 bytes at `c8151ed0` with Rust 1.99.1 (292 s with 16 jobs, dependencies included) |
| `x86_64-unknown-linux-musl` | `zeesm.x86_64`, as `zeesm` in HomeSM's x86-64 Linux archive | 23,405,936 bytes at `be77ba64` (361 s, dependencies included) |
| `x86_64-pc-windows-gnu` | `zeesm.exe`, in HomeSM's Windows test archive | not measured yet |

Cargo unifies features across the whole program, so the features HomeSM's crates turn on apply to zeesm in this build. The HomeSM crates the role links (`homesm-base`, `homesm-protocol`, `homesm-modkit`) leave serde_json's `preserve_order` off: with it, object members keep insertion order instead of sorted order, which changes the order of Tuya datapoints in one frame and the text of stored external identifiers. Of the dependencies zeesm shares with them, only `nix` gains features (`feature`, `process`, `resource`, `signal`, `user`, which only add functions); the others they bring are theirs alone (the WebSocket client and server, the YAML reader).

## The package

Every release variant (`headless`, `headless-zhs`, `full`; `packaging/build_release.py`) and the SMHUB application package (`packaging/build_smhub.py`, the `full` set with `lan-http`) carry `homesm-module`, so one program serves both roles. Installed standalone, the program is started as `zeesm serve` as before: `zeesm module` runs only when a HomeSM core starts it, with its own data folder, and the module role's code does nothing in `zeesm serve`. The SMHUB package keeps its own service, port and data directory; HomeSM's own hub package installs its module program separately (`/opt/homesm/bin/zeesm`), and only one of them may use a radio at a time.

The feature's cost, measured on 2026-11-08 at `c3534d6f` as the stripped release binaries (the shipped release profile: opt-level 3, thin LTO, one codegen unit), each built alone in `zeesm-release-builder:1.95` with 24 jobs and nothing else running (the build without the role took 578 s, the SMHUB package build with it 701 s, dependencies included):

| Build | Without `homesm-module` | With it | Difference |
|---|---|---|---|
| SMHUB package, `riscv64gc-unknown-linux-musl`, `full,lan-http` | 34,599,936 bytes | 38,994,280 bytes | +4,394,344 bytes (+4.4 MB, +12.7 %) |
| `full` release variant, `x86_64-unknown-linux-musl` | not measured yet | not measured yet | not measured yet |

A build of the hub package from source ([deployment](deployment.md#smhub-application-package)) must add `homesm-module` to its features for the module role, and use Rust 1.99, which zeesm and HomeSM's crates need.

## Tests

`tests/homesm_module.rs` (with `--features homesm-module,radio-znp,radio-ezsp`) acts as the HomeSM core over the protocol against the coordinator emulators: hello with its conversations, their purposes, `connects` and `brands`, and its refusal; the network report (type, title, radio, channel, device count, pairing, backup and the conversations that apply); snapshots with each device's network, subscribe and a resumed subscription; a command and its outcome, refusals 1001 to 1003, button events of a remote, a window covering, thermostat, door lock, fan and warning device with their commands confirmed by their reports, pressure, CO2 and PM2.5 readings, a pairing window of 600 s refused and one of 254 s that says until when, and its cancellation, the radio search answering a poll at once with its progress, refusing another conversation by the working one's name and stopping when asked (`a_radio_search_answers_at_once_while_it_works_and_stops_when_asked`), an interview, a backup, a removal, shutdown; the set-up conversation making a new network and taking over a network on emulated Z-Stack and EmberZNet coordinators, the new network made without a question of its channel: on the emulated EmberZNet coordinator, which measures while no network runs on it, "It runs on channel 25, a quiet one here.", on Z-Stack, which does not, "It runs on channel 20.", and on an EmberZNet coordinator that refuses the measurement (`--scan-mode reject`, `the_set_up_makes_a_new_network_on_zeesms_channel_when_the_radio_does_not_measure`) "It runs on channel 20."; a measurement of the channels that fails (`a_channel_measurement_that_fails_says_so_and_goes_back_to_measure_again`: the same refusal on a running network) ending "The channels could not be measured", whose way back measures again; a stopped module's data folder restoring onto a blank radio.

Its core gone (`a_module_whose_core_is_gone_stops_in_order`): with the network running, the test acting as the core closes only its end of the module's standard input, as when the core is killed; the module stops in order and exits with success, and a module started on the same data folder afterwards takes it and reaches `ok`. Stopped with SIGTERM (`a_terminated_module_stops_in_order`, Unix), it stops the same way.

Stopping and starting (`a_network_is_stopped_started_and_restarted_on_request`): on the generic emulator with two devices the network reports `control`; a stop for a network the module does not have is 1001; while "Add another Zigbee network" searches for radios a stop is 1004, naming the conversation; the stop then ends "The Zigbee network is stopped and stays stopped until it is started; its radio is free.", the network and its radio are `stopped`, the module `ok`, the devices `offline` with every value `unavailable`, a command and a pairing window on it are 1006, and a second stop ends "The Zigbee network was stopped already."; killed and started again on the same data folder, the module reports the network `stopped` from its first report, its devices offline and their values unavailable; a start ends "The Zigbee network is running." with the devices online and a command confirmed by its report, and a second start "The Zigbee network runs already."; a restart of the running network and one of a stopped network end `done` with it running; killed and started again, the module starts the network. A network zeesm never ran (`a_network_zeesm_never_ran_is_not_stopped_on_request`: its settings name a port where nothing listens) has no `control`, and its stop is 1002. A start whose radio is gone (`a_start_whose_radio_does_not_answer_fails_with_the_network`: the emulated EmberZNet coordinator ends while its network is stopped) ends `failed` with "The radio did not answer, so the Zigbee network did not start…", the network `failed` with the same detail and the module `failing`.

Two networks (`two_networks_each_with_its_devices_pairing_and_conversations`): the generic emulator, its devices at addresses of their own (`--ieee-base`) and the first an IKEA TRETAKT plug (`--identity "IKEA of Sweden:TRETAKT Smart plug"` with the Identify cluster), set up by hand; the plug reported as maker IKEA, model and suggested name "TRETAKT smart plug", model identifier "TRETAKT Smart plug", nowhere E22x4, with `identify`, which the device acknowledges; "Add another Zigbee network", where the first network's radio is listed as used and not offered, and refused by hand; the network an emulated EmberZNet coordinator holds taken over beside it; the two titles ("Zigbee network on Network coordinator 127.0.0.1:…"), channels and device counts, the first network without `install_code`; pairing refused without `options.network` and for an unknown network; windows on each network open side by side, the second radio's pairing audit receiving only its own window, an install code refused by the first radio; the first network on channel 22 (`--channel 22`, busy on the emulator), the second on 15; "Find the best channel" started for the second network ending "Channel 15 is a good channel" (on the first it would offer to leave channel 22), both channels as they were; the check-up started without a network asking "Which Zigbee network?" and checking the first one's two devices; `setup.start` for an unknown network refused; the backup holding both networks.

A device that leaves (`a_device_that_leaves_and_joins_again_says_when`): the emulated EmberZNet device leaves by itself (`--leave-file`) and announces itself again 1.5 s later; HomeSM sees `left_at` with the device offline, then `joined_at` after it without `left_at`, then the device online after its join interview.

A device brought back (`a_device_that_left_is_reconnected_as_itself`): `reconnect` without a device is an error step, with a device that answers `done` naming it, with an unknown one 1001; the emulated EmberZNet device leaves (`--leave-file`, once its announcement at the start went out; until it announces itself again it hears nothing, and every unicast to it is undelivered) and announces itself again only 1.5 s after the network next permits joining (`--return-when-permitted`); with a pairing window open (opened before the device left) the conversation is 1004; once the window is cancelled, it waits ("Waiting for “…”", "The Zigbee network stays open for it for 4 minutes."), and the device's return ends it `done` with its id, the device online without `left_at`.

Reading again (`a_device_that_is_awake_is_read_again_on_request_and_a_sleepy_one_is_not`): of two emulated devices on batteries with node descriptors, the router is read twice in a row (`{}` both times) and the end device is 1002; an unknown device is 1001.

A sleeping device's version (`a_sleepy_device_reports_its_firmware_version_once_it_is_heard`): of two emulated devices on batteries with node descriptors, the router reports `installed` 0x01000000 from the read at start while the end device, which answers the read only within 3 s after it sent a frame (`--sleepy-ota-version`), reports no firmware yet; once it reports a temperature (`--attribute-file`), zeesm reads it and it reports `installed` 0x01000002.

Firmware (`an_image_in_the_firmware_folder_is_found_and_installed`): before any check the emulated switch reports `installed` 0x01000000 and nothing else, from zeesm's read of its OTA client; a check of every device with the module's `firmware/` folder empty ends "1 device looked up; 0 updates found." and the switch keeps `installed` with `checked_at` and no update; an OTA file put into the folder for the switch's manufacturer and image type is then found: a check of every device reports `installed` 0x01000000 and the update to 0x01000005 with `keep_powered` and ends "1 device looked up; 1 update found."; a version not offered is 1003; an update cancelled at once ends `cancelled`; the update of the offered version reports `updating`, refuses a second one with 1004, is looked up for its device, scheduled and sent, ends "The device runs firmware 0x01000005 now.", and the device then reports `installed` 0x01000005 without an update; a check of the device alone then ends "1 device looked up; 0 updates found.".

The conversations, against the emulators:

- on the generic emulator: a group made with the one switch that serves the Groups cluster, relabelled and removed; a scene stored in its light as number 7, recalled and removed; a binding from a switch that sends On/Off and Level to one that takes On/Off alone, so only On/Off is asked, and its removal; the check-up offering the map, then checking again; the map naming the coordinator as the first switch's parent and that switch as the others' parent; on channel 22 (`--channel 22`), "Find the best channel" starting with its progress step, then "Channel 25 is quieter than channel 22" with **Move to channel 25** and **Not now** and no table, **Not now** ending "The network stays on channel 22", the move ending "Your network now runs on channel 25" with the network report showing it, and a third time "Channel 25 is a good channel", "Nothing to change.";
- on the emulated EmberZNet coordinator with its Touchlink light: a search the person stops (`{"cancel": true}`, "It was stopped."), a search that finds the light by its address, the light blinking, and the light reset and added with the network open for three minutes;
- two emulated EmberZNet coordinators: the network moved from the first to the blank second through the radio search's form; the radio it runs on is refused as the new one, the confirmation offers `move`, `settings` and `back`, the second radio receives the network's security state, the settings name it, and the same devices come back.

The network set-up's ways on, against emulated EmberZNet coordinators set up by hand:

- an unfinished creation finished after a restart (`an_unfinished_creation_is_finished_after_the_module_starts_again`): the NCP takes no connection, once, right after it formed the network (`--no-network --restore-mode lost-readback`), so the creation's readback cannot run; the set-up says **The new Zigbee network was not finished** with channel 25, the radio's address and why, offering `resume`, `fresh` and `other`, never "The radio did not answer as a Zigbee coordinator"; the settings name the network without `autostart`; the module is killed and started again on the same data folder, "Set up the Zigbee network" begins with the same step, and `resume` ends "The Zigbee network is running", the network running on channel 25 and starting with the module, after which the set-up shows the network (`add`, `reach`, `keep`);
- one that fails again and starts afresh (`an_unfinished_creation_that_fails_again_starts_afresh_on_its_radio`): the NCP's first formation reads its network key back wrong (`--readback-faults 1`), so the creation cannot confirm its keys ("the radio did not finish forming it, or did not confirm its keys"); `resume` verifies the same key and the same step comes back; `fresh` drops the network, finds the creation's network on the radio and makes a new one at once, which runs, "It runs on channel 25, a quiet one here.";
- one dropped for another radio (`an_unfinished_creation_is_dropped_for_another_radio`): `other` lists the radios again, a new network is made on a second, blank NCP, and the settings name that radio alone;
- an identified radio and one that does not answer (`a_radio_the_search_identified_is_connected_to_without_asking_its_settings`): an emulated EmberZNet coordinator at `127.0.0.37:6638` behind a SMLIGHT information page ("A network coordinator at an address"), read ok, goes from the list straight to "Connecting to the radio", without the radio's settings; **What should the radio run?** offers `settings`, whose form is filled with the address, port 6638 and EmberZNet; settings at a port where nothing listens give **The radio did not answer** ("Nothing answered as a Zigbee coordinator at 127.0.0.1:…") with `settings`, `again` and `other`; `settings` fills the form with what was tried, and the coordinator's address then takes over its network.

`tests/homesm_search.rs` makes the module's search of what a coordinator search found, less the network's radio, through zeesm's quick reading, within its bound: a USB stick on a pseudo-terminal whose emulated Z-Stack answers only at 460,800 baud with RTS/CTS (it did not answer the quick reading and is offered to be asked at every speed; asked so, it is found at the seventh step, its settings taken from what answered and identified, so the set-up connects without asking them), a silent serial radio (its quick reading did not answer; asked at every speed and stopped at its second step, it ends at once as "Stopped before it answered", its port free for the next reading), an emulated EmberZNet coordinator announced as Z-Stack (its firmware chooses EmberZNet, and it is identified), a silent port (failed, nothing answered, not identified), a serial port another program holds (a warning naming the program, not opened, not identified) and the network's radio (listed first, used, not read, not offered). The SMHUB boards and the chips of their models, the console and a Bluetooth chip, and who holds a port (a lock, an open file, a command line, a UUCP lock file) are tested in zeesm's core (`src/serial_ports.rs`, `src/coordinator_discovery.rs`), the steps and radios of a reading in `src/radio_sweep.rs`. Unit tests in `src/homesm/` cover the translation, the commands and outcomes, the backup copy, each reading's verdict, firmware and Zigbee generation in words, the radio list and its four-column table with the networks' radios, the settings a reading fills and whether it identified the radio (an SMHUB's slot without flow control at its preset's speed, another radio at what answered), an identified radio's settings as the set-up connects with them and the form filled again from what was tried, zeesm's refusals and radio failures in words (a radio that does not answer, an unfinished network, a busy gateway, any other), an unfinished creation or restore from its operation with its ways on and whether a radio holds the network the creation left, how a device is named in the conversations, what the measurement of the channels advises (a good channel, a quieter one, none measured), the Touchlink list, the check-up and the map as tables, a device's product name, model identifier and suggested name (and the product code where nothing else names it), when it joined and left, a device's `firmware` from zeesm's check results and how an update's record reads as HomeSM's operation (`src/homesm/firmware.rs`), the reconnect conversation's wording and the end of its permit to join, the networks' titles, when a network counts as set up, a network's state while it stops, which networks HomeSM stops and starts, a failed start in words, and the radios the networks use in the radio list (a coordinator with two radios, one of them a network's), and a USB device of unknown kind not read.

Not verified: any real radio or device, an SMHUB or HomeSM's core with these conversations; an interrupted creation on a real radio (a TI CC2674P10 network coordinator or an SMHUB's radio), and its ways on with Z-Stack (the emulated Z-Stack coordinator has no way to interrupt a creation briefly); the radio search on an SMHUB or with a real USB radio since it reads radios through zeesm's reading (the step limits above are computed, not measured); Touchlink with a real light, a channel move with real sleeping devices, a radio move between real coordinators, bindings on a real battery remote; the conversations on emulated Z-Stack (Touchlink on it is tested by zeesm's gateway tests, not through the module); two networks on real radios (an SMHUB's two, an SLZB-Ultima3's two), a TRETAKT plug's identify on the real plug, a real device's leave and return; the reconnect conversation with a real device, its "Open again" after the 254 s ran out (no test waits that long) and another device joining in its place (no emulator lets a new device join while the network is open); the version read of a real device, awake or sleeping; a firmware update of a real or sleepy device, or one that waits for another update on its network; an update followed again after the module started again; a network stopped on a real radio and its port opened by another program meanwhile (an SMHUB's radio flashed while its network is stopped), and a stop whose checkpoint capture goes on after it (the emulators' captures end within the stop).
