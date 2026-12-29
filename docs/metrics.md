# Metrics

Every Minerva server reports metrics in the Prometheus text format at
`http://127.0.0.1:9464/metrics`, whichever engine it runs in. They are always recorded and
always served; only the address can be changed.

**The endpoint has no authentication and no encryption.** It says how many units each side has,
which is worth hiding from players. That is why it only listens on the machine itself by default.
If Prometheus runs elsewhere, prefer an agent on the game host that forwards the metrics. Listen
on another address only in a network you trust, never on the internet.

## Address

| Adapter | How to change it |
| --- | --- |
| Arma 3 | The environment variable `MINERVA_METRICS_ADDR` of the game's process |
| DCS World | `metrics_address` in `minerva-config.lua`, or `MINERVA_METRICS_ADDR`, which goes first |

The value is an IP address and a port, such as `127.0.0.1:9465`; host names do not work. An
empty variable counts as unset. For an Arma 3 server under systemd:

```ini
[Service]
Environment=MINERVA_METRICS_ADDR=127.0.0.1:9465
```

It is read when the Minerva server starts, so a change takes a restart of the game.

A problem with the address never affects the game or the gRPC server. It is logged with its reason,
and then:

- **a value that is not an address** is replaced by the default
- **an address that cannot be used**, usually because the port is taken, leaves this server without
  metrics until the game is restarted

**Two servers on one host** cannot share the default port. The one that starts second runs
without metrics, and which one that is can change with every restart. Give each its own address.

Arma 3 logs `[minerva] metrics on http://<address>/metrics` on success, or a line with
`call 'metrics' failed` and the reason, at every mission start. DCS World logs only a failure, once,
in `dcs.log`.

## Scraping

Anything but `GET /metrics` is a 404. Every connection is closed after one answer, or after 10 s, and
only 16 are served at a time. More are closed at once.

For Prometheus on the game host:

```yaml
scrape_configs:
  - job_name: minerva
    static_configs:
      - targets: ["127.0.0.1:9464"]
```

For Grafana Alloy on the game host, sending to a Prometheus elsewhere:

```alloy
prometheus.scrape "minerva" {
  targets    = [{"__address__" = "127.0.0.1:9464"}]
  forward_to = [prometheus.remote_write.default.receiver]
}

prometheus.remote_write "default" {
  endpoint {
    url = "https://prometheus.example.com/api/v1/write"
  }
}
```

## What the labels can be

Labels only have values from fixed lists. Ids, names, addresses and other text from the game or a
client are never among them, because a player can put their name into a group's, and because
Prometheus keeps a series for every value it has ever seen.

Series are there with the value 0 before anything was counted. The exception is
`minerva_grpc_requests_total`, where a code other than `Ok` shows up with the first such response.

Counters start at 0 when the Minerva server starts. Those of the Arma 3 adapter, `minerva_arma_*`,
belong to the extension instead: they start at 0 with the game's process, and go on if only the server
is stopped and started again.

## Metrics of every server

### Messages and subscribers

There are two streams, `group` for `SubscribeGroupUpdates` and `simulation` for
`SubscribeSimulationUpdates`.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `minerva_stream_messages_sent_total` | counter | `kind` | Messages sent, once for every subscriber that got one. `group_snapshot` and `simulation_snapshot` are the state at the time of subscribing; `group_upserted`, `group_removed` and `simulation_state` are what changed since. |
| `minerva_stream_bytes_sent_total` | counter | `stream` | Size of those messages, with gRPC's 5 bytes in front of each, but without HTTP/2 and TCP. |
| `minerva_stream_messages_dropped_total` | counter | `stream` | Updates that were overwritten before a subscriber that fell behind could get them. Includes updates of a side it did not ask for. |
| `minerva_stream_clients` | gauge | `stream` | Subscribers connected now. |
| `minerva_stream_clients_connected_total` | counter | `stream` | Subscriptions started. |
| `minerva_stream_clients_disconnected_total` | counter | `stream`, `reason` | Subscriptions ended. `client_gone`: the client left. `lagged`: it fell behind and was aborted, so it has to subscribe again. `server_stopped`: the server ended it. Hardly ever seen, as the endpoint usually stops as well. |
| `minerva_grpc_requests_total` | counter | `method`, `code` | Responses by RPC, such as `GroupService/ListGroups`, and gRPC status code, such as `NotFound`. A subscription counts once, with the code it started with. Calls to anything that is not in the contract have the method `other`. |

A message counts as sent once it is queued for the connection. If the client leaves at that moment,
up to 16 of the last ones may not have reached it. The bytes are counted later, when they are handed
to the connection.

### Commands

`kind` is `move`, `search_and_destroy`, `defend_zone`, `patrol`, `support` or `stop`.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `minerva_commands_received_total` | counter | `kind` | `SendCommand` requests. One without a command has no kind and only counts as a request. |
| `minerva_commands_completed_total` | counter | `kind`, `result` | The same commands once they have a result, exactly one each. |
| `minerva_command_duration_seconds` | histogram | `kind` | Time from receiving a command to its result, for the first four results below. The others say nothing about the game. |
| `minerva_commands_pending` | gauge | | Commands the adapter was given and has not answered. |

| `result` | Meaning |
| --- | --- |
| `success` | The adapter gave the order. |
| `failed` | The adapter refused it. |
| `timeout` | The adapter did not answer in time. The order may have been carried out. |
| `cancelled` | The mission ended first. |
| `unsupported` | The adapter does not support this kind. |
| `unknown_target` | The server knows no group or zone by that id. |
| `invalid` | Malformed, answered with `INVALID_ARGUMENT`. |
| `abandoned` | The client left before there was a result. |

### State

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `minerva_engine_updates_received_total` | counter | `kind` | Updates from the adapter: `group_upsert`, `group_removal`, `unit_upsert`, `unit_removal`, `simulation_info`, `simulation_state`, `locations` and `reset`. Includes those that changed nothing. |
| `minerva_state_last_update_timestamp_seconds` | gauge | | Unix time of the latest of them, 0 before the first. `time() - minerva_state_last_update_timestamp_seconds` is how old the state is. |
| `minerva_groups` | gauge | `side` | Groups the server holds. |
| `minerva_units` | gauge | `side`, `category` | Units it holds. As in the contract, a crewed vehicle is one unit. |

`side` is `blufor`, `opfor`, `independent`, `civilian` or `unspecified`, and `category` is `infantry`,
`vehicle`, `plane`, `helicopter`, `ship` or `unspecified`.

Groups and units are counted during the scrape. The game cannot update the state meanwhile, which
takes about 50 µs for 1000 units.

### Server

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `minerva_build_info` | gauge | `adapter`, `version` | Always 1. `adapter` is `arma3` or `dcs`, `version` that of the adapter. |
| `minerva_server_start_time_seconds` | gauge | | Unix time at which the Minerva server started. The game's process is older, as the server only starts with a mission. |

## Metrics of the Arma 3 adapter

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `minerva_arma_extension_calls_total` | counter | `command`, `result` | Calls from the addon to the extension by function, such as `group:upsert`, and whether they were `ok` or an `error`. A call whose arguments cannot be parsed is not counted. It is logged, as all failed calls are. |
| `minerva_arma_extension_call_duration_seconds` | histogram | `command` | How long the game waited for the extension. Does not include converting the arguments and the result, which for `group:upsert` is most of the cost. |
| `minerva_arma_push_turns_total` | counter | `result` | Turns of groups in the push cycle: `pushed` if there was a call to make, also if it failed, or `skipped` if nothing had changed. The same counts as in the log's `push stats`. |
| `minerva_arma_follower_kicks_total` | counter | `direction` | Kicks of stalled followers: `toward`, `back`, `left`, `right` or `far`. This is the direction the extension decided on. If the terrain does not allow it the addon goes another way, and only the log says which. A kick that cannot be given at all is decided on again at the next check, and counted again. |
| `minerva_arma_follower_hand_backs_total` | counter | | Kicked followers that were told to follow their leader again. |
| `minerva_arma_follower_give_ups_total` | counter | | Followers left alone after every kick was in vain. |
| `minerva_arma_watched_groups` | gauge | | Groups on a route whose followers are watched for stalling. |
| `minerva_arma_fps` | gauge | | Frames per second of the server, averaged over 16 frames (`diag_fps`). |
| `minerva_arma_fps_min` | gauge | | Frames per second by the slowest of 16 frames (`diag_fpsMin`). |
| `minerva_arma_mission_time_seconds` | gauge | | Time since the mission started. |
| `minerva_arma_players` | gauge | | Players, without headless clients. |
| `minerva_arma_ai_units` | gauge | | Living soldiers and crew members that no player controls, on any machine. |

The gauges and `minerva_arma_push_turns_total` come from one call every 5 s. The gauges are missing
before the first one, when a mission ends, and whenever there was no call for 20 s, such as while the
game hangs or is paused. The counters go on across missions.

The addon starts a push cycle with a `sim:state` call, so
`rate(minerva_engine_updates_received_total{kind="simulation_state"}[1m])` is the number of cycles per
second: 1 or slightly less. If it is clearly lower, the server cannot keep up.

The DCS World adapter has no metrics of its own.
