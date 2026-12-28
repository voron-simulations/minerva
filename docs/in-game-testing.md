# In-game testing

Manual smoke test of Arma 3 (Windows) <-> `minerva-server` <-> SunTzu (WSL; with mirrored
networking, `127.0.0.1:50051` is reachable from both sides). There is no automation for
this -- `cargo test`/`hemtt check` cover the extension and its SQF in isolation, not a
real client end to end.

## Setup

1. **Get the mod.** Download the `addon` artifact from a CI run of this branch (or
   `main`, once merged) on GitHub Actions -- built by `.github/workflows/build.yml`'s "Build
   addon" job via `hemtt release`. Do not use a nightly release that predates the
   `minerva-server` rebuild (minerva-arma3 PRs #130/#131, from before the monorepo): it won't
   have `group:upsert`'s units arg. Unzip it; it contains an `@minerva` folder.
2. **Install it.** Copy `@minerva` into your Arma 3 install directory (next to `@cba_a3`,
   which you also need -- <https://steamcommunity.com/sharedfiles/filedetails/?id=450814997>).
   The extension is unsigned, so **BattlEye must be disabled** for this profile/launch
   (`-noBattlEye`, or disable it in the launcher) -- otherwise the game silently refuses to
   load `minerva_x64.dll`.
3. **Copy the test mission.** Copy `arma3/.hemtt/missions/minerva_test.VR/` into your Arma 3
   profile's `missions/` folder (typically
   `Documents/Arma 3/missions/minerva_test.VR/`). It spawns one infantry squad per side
   plus a crewed tank, and enough extra BLUFOR squads to bring the mission to ~50 groups
   (see its `init.sqf`).
4. **Launch Arma 3** with `@minerva` and `@cba_a3` enabled and BattlEye off, then **Editor
   -> VR -> minerva_test -> Preview**.
5. **Run SunTzu** in WSL: `dotnet run --project src/SunTzu.Web` (real client -- omit
   `--mock`). Default endpoint `http://127.0.0.1:50051` and side `BLUFOR` should just work;
   override via `appsettings.json` or the command line if your setup differs.

## Checklist

- Arma's `.rpt` log (`%localappdata%\Arma 3\<profile>.rpt`, or the profile's own folder)
  has no `[minerva] call '...' failed` lines (see `adapter.md` for the log lines).
- SunTzu's map shows groups and units scaled to the VR world's actual size, north up.
- **Staggering**: with ~50 groups in the mission, pushes should be spread across roughly a
  second, not all landing in the same instant. A temporary `diag_log` in
  `fnc_schedulePush.sqf` (or watching `GVAR(cycleCursor)` in the debug console) should
  show it climbing steadily across several frames per cycle, not jumping straight to the
  group count.
- Kill a unit (debug console: `player setDamage 1` on a non-player, or the "Kill" module):
  it disappears from its group within a frame (not up to a second later), the group's
  readiness updates, and it does not reappear on a later push.
- Delete a unit (`deleteVehicle`), and have a unit board/leave the tank: membership
  updates on both sides with no ghosts (a unit shown as both a lone soldier and part of
  the vehicle's crew, or lingering after removal).
- Click-to-move on SunTzu's map: a waypoint appears in Arma at the clicked spot (on the
  ground -- the map doesn't know terrain height), and SunTzu shows the command result as
  SUCCESS.
- After that click-to-move, SunTzu shows the commanded waypoint on the group, and a group
  nobody commanded shows none (Arma's implicit start waypoint is not reported).
- **Commands, names and locations**: see the next section.
- Restart the mission preview: SunTzu's map clears and repopulates from the fresh
  simulation state, rather than showing stale groups from the previous run.
- **Large-group check**: the crewed tank's group and the 8-man squads should all push
  without a `callExtension` argument-size error in the `.rpt`; watch the frame time in the
  debug console (`diag_fps`/`diag_frameNo`) while previewing to sanity-check
  `fnc_pushGroup.sqf`'s per-frame cost isn't visible against everything else running.

## Commands, names and locations

These checks use [`buf curl`](https://buf.build/docs/curl/usage/) from the repo root, because
SunTzu may not offer every command and the server has no gRPC reflection (the `.proto` files
supply the schema). On a dedicated server the `[minerva]` lines are in the journal:
`journalctl -fu <unit> | grep '\[minerva\]'`. Define two helpers:

```sh
ADDR=http://127.0.0.1:50051
rpc() { buf curl --schema proto --protocol grpc --http2-prior-knowledge -d "$2" "$ADDR/minerva.v1.$1"; }
send() { rpc CommandService/SendCommand "$1"; }
```

VR has no named places, so run the location and zone checks on Altis or another real map (any
mission with an AI group will do).

1. **Names and player control.** `rpc GroupService/ListGroups '{}'`. Every group has the `name`
   the game shows for it. A group you lead as a player has `playerControlled: true` (the field
   is left out when false); one that you are in but an AI leads does not. Take two AI group ids
   from here for `$G` and `$H` below.
2. **Supported commands.** `rpc SimulationService/GetSimulationInfo '{}'` lists the kinds
   `MOVE`, `SEARCH_AND_DESTROY`, `DEFEND_ZONE`, `PATROL`, `SUPPORT` and `STOP`.
3. **Locations.** `rpc LocationService/ListLocations '{}'`. On Altis: `Kavala` and the other
   towns with correct names (accents intact) and positions; `airfield:main` and the secondary
   airfields with `CAPABILITY_AIRPORT`, each on a runway. The journal has one
   `locations: <n> published` line with the same count. On VR the list is empty, or if not, note
   what is in it. Restart the mission: the ids are the same.
4. **DefendZone by position.** `send '{"defend_zone": {"group_id": "'$G'", "position": {"x": 1000, "y": 1000}}}'`,
   with a point near the group. It returns SUCCESS, the group walks there and stays;
   `rpc GroupService/GetGroup '{"id": "'$G'"}'` shows one `WAYPOINT_TYPE_GUARD` waypoint and
   `hasTask: true`, also minutes after arrival. Put an enemy in view: the group fights but
   does not leave for good.
5. **DefendZone by zone.** `send '{"defend_zone": {"group_id": "'$G'", "zone_id": "Kavala"}}'`:
   the same, at the town's center. With `"zone_id": "nowhere"` it returns
   `COMMAND_RESULT_FAILURE`, `unknown zone nowhere`, and the group keeps its previous order.
   With neither `zone_id` nor `position` the call itself fails with `invalid_argument`.
6. **Support.** `send '{"support": {"supporter_group_id": "'$G'", "supported_group_id": "'$H'", "support_type": "medical"}}'`.
   The journal has `support: <a> follows <b> (type: medical)`, with the ids of G and H, and G moves to about 15 m from
   H's leader. Send H somewhere 300 m away with a Move: G sets off again within about 5 s of H
   having gone 25 m, and arrives after it. Check that G keeps moving in between rather than
   stopping at each new leg, and that a vehicle supporting infantry does not run anyone over.
7. **Support ends.** While G follows, send G a Move: it goes there and stays there when H moves
   on. Start the Support again and delete or kill all of H: within 5 s the journal has
   `support: ... stopped following ...: a group is gone`, once, and G finishes its leg. A Support
   naming an unknown group returns `unknown supported group <id>`, and one naming the
   group itself fails with `invalid_argument`.
8. **Stop.** Send G a Move far away, and while it walks `send '{"stop": {"group_id": "'$G'"}}'`.
   It halts within seconds instead of finishing the walk, and within about a second
   `GetGroup` shows no `waypoints` and no `hasTask`, while `waypoints` in the debug console has a
   `HOLD` at index 1. Then send a Move again: the group obeys it, and the `HOLD` is gone. Repeat
   with the tank, with a helicopter in flight (it hovers, and stays there for several minutes),
   and with a group that is following another (it does not set off again when H moves). Send Stop
   to a landed helicopter (it must not take off) and to infantry riding in another group's vehicle
   (note whether they get out).
9. **Stop near an enemy.** Put an attack helicopter on a looped patrol with an enemy group 1 to 2
   km away that it knows about, and send Stop. Note `combatMode` of its group before and after:
   it must be the same. Log its distance to where Stop was sent every 5 s for 3 minutes. Before
   the `HOLD` was added it flew about 1 km straight at the enemy. It may fire and turn; note how
   far it goes and whether it comes back. Then send a Move away from the enemy: it must obey. If
   it still leaves for good, the `HOLD` is not enough, and `docs/adapter.md` is to say so. Repeat
   with an infantry group in contact.
10. **Looped patrol.** `send '{"patrol": {"group_id": "'$G'", "loop": true, "waypoints": [{"x": 1000, "y": 1000}, {"x": 1100, "y": 1000}]}}'`.
    `GetGroup` shows exactly two `WAYPOINT_TYPE_MOVE` waypoints, none unspecified, on every
    leg and not only the first, `hasTask` stays true, and the group keeps going around.
11. **Aircraft and targets without an altitude.** For a helicopter in flight, and again for a
    plane, send a Move, a DefendZone and a Support without any `z`. `GetGroup` shows the
    waypoint's `position.z` at about the terrain height there plus the aircraft's height above
    ground when the order was sent (at least 100 m), and the aircraft neither descends towards
    the target nor hits the ground, also with a target on a hill higher than the start. Send the
    same Move to a landed helicopter, and to infantry riding in a flying one: the waypoint is on
    the ground.
12. **Wind.** `setWind [10, 0, true]` in the debug console, wait a few seconds: smoke drifts east,
    and `rpc SimulationService/SubscribeSimulationUpdates '{}'` shows a `windDirection` of about
    0 (left out when exactly 0).
13. **Groups the server does not run.** Repeat 4, 6 and 8 for a group on a headless client,
    if there is one: it behaves the same. For a group you lead, the commands return SUCCESS and
    the waypoints appear on your map, but nothing moves you.
14. **Completed waypoints.** Send a Move and wait for the group to arrive: `GetGroup` shows no
    `waypoints` and no `hasTask`. Send a one-way patrol of three points: the list gets one shorter
    at each point, and is empty after the last.
15. **Active Support.** With G supporting H and standing next to it, `GetGroup` for G shows
    `hasTask: true` and no `waypoints`. After a Stop to G, `hasTask` is gone.
16. **Wiped-out group.** Subscribe with `rpc GroupService/SubscribeGroupUpdates '{}'`, then kill
    every member of a group (`{_x setDamage 1} forEach units <group>`): a `removedId` arrives
    at once, `ListGroups` no longer has the group, and a Move to it returns
    `COMMAND_RESULT_FAILURE`, `unknown group <id>`. Do the same with `deleteVehicle` instead of
    `setDamage`: it is gone within about a second. Then have a new unit join the empty group
    (`[<unit>] joinSilent <group>`, if `isNull <group>` is false): it is listed again within about
    a second under the same id, and takes orders.
17. **Command log.** Every command above has exactly one
    `[minerva] command: <kind> for <id>: ok` line in the journal. Kill a group and send
    it a command in the same instant, if you can: the line says
    `failed, group has no living member`.
    Before all this, give two groups a name you can search for
    (`<group> setGroupIdGlobal ["NameCheck"]`), and use both in a Support that ends because one of
    them is killed. No `[minerva]` line contains `NameCheck`; all show ids such as `2:5`. For the
    failed-call line, run `"minerva" callExtension ["stop", []]` in the debug console on the
    server: the `call 'group:upsert' failed` lines show `<redacted>` as the third argument. Restart
    the mission afterwards.
18. **Ships.** Place a crewed boat and, where the map has water, an SDV: `GetGroup` shows
    `UNIT_CATEGORY_SHIP` for each. A tank and an amphibious APC in the water are still
    `UNIT_CATEGORY_VEHICLE`.

## Open investigations

Seen in a live test on Stratis, cause unknown. Collect the data below before changing anything.

- **Vehicles left behind.** In a group of four vehicles, three stopped for good during a series of
  SearchAndDestroy, Support and Move commands, while the leader went on. All were at 100% health.
  When it happens again, run in the debug console for each vehicle and its driver:
  `canMove`, `fuel`, `isEngineOn`, `getPosATL`, `alive driver _v`, `currentCommand`, `unitReady`,
  `expectedDestination`, `stopped`, `behaviour`, `isNull objectParent` of the driver, and
  `formLeader`; and for the group `waypoints`, `currentWaypoint`, `formation`, `combatMode`,
  `attackEnabled` and `leader`. Look at whether the vehicles are stuck on terrain or each other,
  whether crews have got out or changed group (`units _group`, `assignedVehicle`), and which of
  the commands in the journal they stopped after. Then try, one at a time, another Move and
  `(units _group) doFollow (leader _group)`, and note which gets them going. Repeat with the same
  waypoints placed in the editor, without Minerva, to tell an engine problem from ours.
- **Waypoints off by up to 6.5 m.** A waypoint can land about 6.5 m from the point that was
  requested. Compare the request with `waypointPosition` right after the command, on both axes and
  in height, for a target with `z` (radius -1) and without (radius 0), on open ground and next to
  buildings, rocks and trees, and for infantry, vehicles and aircraft. The wiki describes radius 0
  with a position as imprecise placement, like that of `setVehiclePosition`, and -1 as exact, so
  see first whether only targets without `z` are off.
