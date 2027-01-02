# Dangerous actions

zeesm is run by administrators. Security rests on sign-in (the web UI administrator password, the one-time setup code and browser sessions) and on scoped API credentials for external clients, as described in [Security](security.md) and [Credential administration](credentials.md). A few management actions can permanently remove, replace, erase or move a network, a coordinator's contents or a device record. These are the dangerous actions. They need nothing beyond the scopes and grants of the action itself:

- permission scopes decide who may run them at all;
- the web UI asks once in a standard confirmation dialog before it sends one, against mistakes;
- action discovery marks them `dangerous`, so API and MCP clients can ask their own user first.

Over MQTT, configured connector settings decide which of these requests the broker may carry ([MQTT](#mqtt)).

## Actions and their consequences

| Action | Why it is dangerous | Scopes |
| --- | --- | --- |
| `network.create` | With `erase_existing` it erases another network the coordinator still holds, without keeping a backup of it. With `replace_network` it gives up the network's identity and keys on a blank radio, so every device must pair again. Plain creation on a blank radio is the same action | `read` and `network.manage` |
| `network.reset` | Erases the network from its coordinator (the host-stack state file), deletes its private coordinator snapshots and creates a fresh network with a new key: every device must pair again, bindings and scenes are removed and groups lose their members. Encrypted exports remain the only way back | `read`, `network.manage` and `backup.manage` |
| `network.recover` | Writes a coordinator checkpoint onto the radio. `accept_incomplete_devices` restores without the Zigbee 4.0 tokens or keys the checkpoint could not hold, so those devices may need pairing again; `accept_firmware_change` restores onto other coordinator firmware or moves the network onto a radio of another type; `adopt_radio` gives the network to a radio with another address, which takes the coordinator address (a host-stack network moves to another radio co-processor); `replace_network` erases the copy of another stopped network of this gateway that the radio holds, and this network's old copy on its previous radio, before writing | Whole-network `read`, `backup.manage` and `network.manage`, also on the network `replace_network` names |
| `network.failover` | Restores the network onto its backup radio and erases what that radio held. With `backup_takes_address` the backup radio takes over the coordinator's address, permanently on firmware that has only the one-time manufacturing token | Whole-network `read`, `backup.manage` and `network.manage` |
| `network.move_back` | Replaces the main radio's older copy of the network, which may hold devices that joined after the snapshot, and then erases the backup radio | Whole-network `read`, `backup.manage` and `network.manage` |
| `network.remove` | Deletes the network's definition and every record it owns, its private coordinator snapshots and a host-stack network's state file and Green Power table; encrypted exports stay until they expire unless `keep_backups` is false | `configuration.manage` without network or resource limits |
| `network.channel.set` | Devices that miss the announcement stay on the old channel and lose contact with the network | `network.manage` |
| `network.key.rotate` | Replaces the network key; a device that misses both the new key and the switch, and is not heard while the previous key is still accepted, loses the network until it joins again | `network.manage` |
| `backup.restore` | Writes an archive's coordinator identity and records into a network; with `replace_records` they replace everything the network's record holds | `backup.manage` and `network.manage` |
| `backup.import_coordinator` | Takes over a network that Zigbee2MQTT or ZHA ran, from its coordinator backup: the network gets that identity and its devices, and a blank radio is written with it. If the other application runs the network again, two coordinators run one network. `check_only` changes nothing | Whole-network `read`, `backup.manage` and `network.manage` |
| `catalog.rollback` | Returns to the previous catalog selection, which changes how every device is interpreted | Global `read` and `profiles.manage` |
| `device.leave` | Asks the device to leave the network; it has to pair again to come back | `network.manage` |
| `device.forget` | Deletes the device from the inventory, keeping only a recovery record. A device that still answers is asked to leave its groups and drop its stored scenes and bindings at once; what it does not erase is kept as left on it. Direct control by the device ends: a group made for one of its controls is removed when nothing else uses it | `network.manage` and grants covering every affected record |
| `device.replace` | Moves the failed device's name, settings, groups, bindings and scenes to another device and removes the old device's record | `network.manage` and grants covering the new device and every affected record |
| `network.touchlink.reset` | Returns a Touchlink device near the coordinator to factory new, so it leaves whatever network it was in, possibly another system's; without a named device the first one that answers a scan is reset | `network.manage` |
| `network.touchlink.hue_reset` | Returns the Philips Hue lights with the named serial numbers to factory new on every channel, without an answer to confirm which ones were reached | `network.manage` |

Action discovery marks the whole action, including its harmless forms; for `network.create` and `network.recover` the forms named above are the reason. Any later action that meets the same rule carries the flag too.

The web UI does not offer `network.reset`; API and MCP clients send it with the scopes above.

Saving a backup radio that takes over the coordinator's address (`backup_takes_address` in a `configuration.*` action) is asked in the web UI with the same dialog; the gateway requires only `configuration.manage`, as for any configuration save.

## Web UI confirmation dialog

Every dangerous action in the web UI goes through one reusable dialog. It names the action in its title, states the consequence in plain words (for example the network that will be erased or the number of devices that will need to pair again) and offers **Cancel** and a confirm button labelled with the action, such as **Remove network**, styled as a danger button. Nothing is sent to the gateway before the confirm button is pressed. **Cancel** and Escape close the dialog without sending anything. Keyboard focus moves into the dialog when it opens and back to the control that opened it when it closes; the dialog is announced as an alert dialog with its title and description. There is no typed confirmation.

The dialog guards against mistakes. It is not an authorization step: a principal whose scopes allow an action can send the same request through the API.

## Who may run them

The permission scopes are `read`, `control`, `network.manage`, `profiles.manage`, `configuration.manage`, `backup.manage` and `diagnostics`, each further restricted by network and resource grants ([Wire contracts](wire-contracts.md#permissions-and-dangerous-actions)). A dangerous action is authorized like every other operation: by the scopes in the table above and grants covering its target, checked at admission and again before execution. No scope exists only for dangerous actions. Give management scopes only to the clients that need them; read-only credentials cannot run any of these actions.

## API and MCP clients

Dangerous actions use the ordinary operation envelope through `POST /api/v1/operations`, WebSocket `operations.submit` and MCP `execute`; there is no preparation or approval step. Action discovery (`GET /api/v1/actions`, WebSocket `actions.list`, MCP `available_actions` and the action definition in the OpenAPI schema) carries `dangerous: true` or `false` for every action. A client that acts for a person should ask that person before it sends an action marked `dangerous`. MCP `execute` runs a dangerous action whenever the principal's scopes and grants allow it, so an assistant that holds management scopes can run them; provision such scopes only for clients trusted with them ([MCP](mcp.md)).

The operation record names the principal that submitted the action, with its target, time and outcome, like any other operation.

## MQTT

MQTT requests run as the connector's configured principal, within its scopes and grants. Two settings decide which dangerous requests the broker may carry:

- `[mqtt].destructive_requests` (default `true`) covers the destructive requests: `device/remove` (which runs `device.leave` and `device.forget`, or only `device.forget` with `force`), `network/create` with `replace_network`, `network/recover` with `accept_firmware_change`, `adopt_radio`, `accept_incomplete_devices`, `replace_network` or `erase_other_network`, and `network/failover` and `network/move_back` with `accept_incomplete_devices`, and the Touchlink resets `touchlink/factory_reset` and the `action` request `philips_hue_factory_reset`. While it is on they run like any other request, so anything that may publish to the connector's request topics can run them and broker ACLs are the boundary. Switched off, they are refused with 403 `destructive_requests_disabled` ("Destructive requests over MQTT are disabled ([mqtt].destructive_requests); use the web interface, the HTTP API or MCP").
- `[backup].mqtt_recovery` (default `false`) enables `network/recover`, `network/failover` and `network/move_back` at all; without it they are refused with 403 `permission_denied` ("MQTT coordinator recovery is disabled.").

Both settings apply together: a `network/move_back` that accepts incomplete devices needs both. Network reset, network removal, backup restore, catalog rollback, channel changes and device replacement are not available over MQTT. The [MQTT compatibility matrix](mqtt-compatibility.md) lists every request.

Which dangerous actions are implemented on which backends, and their remaining obligations, are recorded in [Implementation and acceptance status](implementation-status.md#dangerous-actions-status).
