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
   with the tank, with a helicopter in flight and no enemy near (it hovers, and stays there for
   several minutes),
   and with a group that is following another (it does not set off again when H moves). Send Stop
   to a landed helicopter (it must not take off) and to infantry riding in another group's vehicle
   (note whether they get out).
9. **Stop near an enemy.** Send Stop to an infantry group with an enemy in contact several hundred
   meters away: it stays, moving a little at most when attacked. `combatMode` of the group is the
   same before and after. Do not expect this of a helicopter: one with an enemy in contact flies on
   whether it gets a Stop or a Move, a known limit that [`adapter.md`](adapter.md#commands)
   describes.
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
19. **Exact targets.** Send Moves without `z` to `(3253, 2984)` and `(2150, 5680)` on Stratis, or
    to points right next to a building, a rock and a tree elsewhere. `GetGroup` shows each waypoint
    at exactly the requested `x` and `y`, with `z` at the terrain height. For a point in the sea,
    `z` is about 0, not the depth of the sea bed. Repeat with a looped Patrol: the group keeps
    going around all of its points.
20. **Diagnostics.** Without `MINERVA_DIAGNOSTICS`, no `[minerva] diag:` line appears. With it set to
    `1`, `diag: on` appears at mission start, a Move produces `why=before:move` and, 2 s later,
    `why=after:move`, and then the group has `why=tick` lines every 10 s until it arrives. Every
    field of a line has a value, and no line contains `any`, `<null>` or the `NameCheck` of step 17.
    Kill a unit: one `diag: kill` line. With `MINERVA_DIAGNOSTICS=yes` there is a
    `call 'diagnostics' failed` line and no diagnostics.
21. **Follower kick.** An experiment ([`adapter.md`](adapter.md#commands)). In its one live run so far
    the first kick in a place got the vehicle more than 20 m away in 17 of 22 cases, and the second to fifth, which
    then went the same way as the first, in none of 8. They now go other ways, which is untested in the
    game: the question is whether any of those frees a vehicle. With diagnostics on, send the four-vehicle BLUFOR group of the Stratis test mission a
    Move to a point over land at least 700 m away, and watch `[minerva] follower:` lines and the
    followers' `v` and `pos` for ten minutes. A follower that stands still more than 75 m behind has a `kick` line
    within about 50 s, and a `hand_back` line up to 25 s later. It helped if `moved` is 20 or more and
    the vehicle then keeps going until it is near the leader. A `moved` near 0 means that the vehicle
    ignored the order. If it moves and stalls again each time, the hand-back is what stops it.
    For every `kick` with `kicks` of 2 or more, note `dir` and the `moved` of the `hand_back` after it, and
    whether the vehicle then gets past the place or comes back to it. For `dir=back`, note whether it reverses or tries to
    turn around. Check too that:
    - over land, the kicks of a vehicle that does not get away have `dir` `toward`, `back`, `left`,
      `right` and `far`, in that order, and it sets off that way if it moves at all;
    - a vehicle that stalls again 20 m or more from its last kick starts over with `kicks=1 dir=toward`;
    - nobody gets out of a vehicle at a `kick` or a `hand_back`;
    - a follower that never moves has five kicks at least 60 s apart, one `give_up`, then no more lines;
    - after the leader has arrived the lines go on for followers still behind, and `GetGroup` shows
      no waypoint and no `hasTask` then;
    - with the group halted and formed up, no line appears for several minutes, also after a
      `DefendZone`;
    - after a Stop there are no more lines, also when it is sent between a `kick` and its `hand_back`,
      and the group stays halted. The same for a Support in place of the Stop.

## Open investigations

### Followers that stop obeying

Seen live on Stratis: in a group of four vehicles the followers sat at speed 0 for many minutes at
100% health, while the leader obeyed every order, creeping at about 2 m/s as if waiting for them.
They ignored up to five orders. All woke up within 5 s of a kill about 2 km away, and one then
drove to the target of an order given 16 minutes earlier. Infantry also stalled on a looped patrol.

Later runs with the diagnostics log showed the same for vehicle groups after Move, SearchAndDestroy
and Patrol orders, with every logged value normal. The followers stopped within about 40 s of the
order. Their `dest` was either empty or a point in the formation about 13 m away that never changed.
That suggests that followers drive to places in the formation rather than to the group's waypoints,
and that planning the way there gets stuck, but nothing has confirmed it.

**Tried without effect: splitting long legs.** A build that cut every leg of more than 500 m into
shorter ones with extra waypoints was compared with one that did not, with identical orders and one
run per order. The followers stalled on both, three out of three, and a lone APC stood still for 385 s on the way
to an extra waypoint at the waterline. The change was taken out again. One run per order is little, but
do not try it again without a new reason to think that the length of a leg matters.

**Being tried: kicking followers.** Sending the same order again never helped, but a new order to
a point 42 to 56 m away got stalled leaders going three times out of three, and sometimes their followers
within 2 s. The addon now gives a stalled follower such an order by itself
([`adapter.md`](adapter.md#commands)). In one live run that worked for most first kicks (17 of 22), but
never when it was repeated in the same place (0 of 8). The two vehicles kicked five times moved 0 to 8 m each time,
which looks like something in the way towards the leader, so repeated kicks now go other ways. Step 21
above is how to find out whether that helps.

**Reproduce.** Turn on the [AI diagnostics](adapter.md#ai-diagnostics) and restart the server. Use
the helpers above, with `ADDR` set to the server, and take for `$G` a group of at least three
vehicles and for `$H` another group of the same side, some distance away. Start logging first:

```sh
journalctl --user -fu <unit> -o short-iso | grep --line-buffered '\[minerva\]' | tee diag.log
```

Then send, with targets on land 500 m to 1 km apart:

```sh
send '{"move": {"group_id": "'$G'", "position": {"x": X1, "y": Y1}}}'                 # wait 3 minutes
send '{"search_and_destroy": {"group_id": "'$G'", "position": {"x": X2, "y": Y2}}}'   # wait 5 minutes
send '{"move": {"group_id": "'$G'", "position": {"x": X3, "y": Y3}}}'                 # wait 5 minutes
send '{"support": {"supporter_group_id": "'$G'", "supported_group_id": "'$H'", "support_type": "escort"}}'   # wait 5 minutes
```

Do not send the next order early because a vehicle stands still: that is the state to capture. If
nothing stalls, run it again with an enemy group 1 to 2 km from the route. Once followers have been
still for 5 minutes, cause a kill far away, or wait for one, and keep logging for another minute.

**Extract.** For group `2:5`:

```sh
grep 'diag: unit .* g=2:5 ' diag.log | grep -E ' (cmdr=1|veh=-) '   # vehicle commanders, men on foot
grep 'diag: unit .* u=2:17 ' diag.log                        # one unit over time
grep -E 'command: .* for 2:5:|why=(before|after):.* g=2:5 ' diag.log
grep 'diag: kill' diag.log                                   # then compare t= with the first v= above 0
grep 'diag: cap' diag.log                                    # lines are missing if there are any
```

**Read.** Compare the followers (`lead=0`) with the leader, in the lines between two orders. In a
vehicle, look at the `cmdr=1` line for the orders and at the `drv=1` line for the driving. These
readings follow from what the commands are documented to return. Live groups have shown that `ready`
and `cmd` do not tell a stalled vehicle from a driving one: a leader has `ready=0` whenever it is
under orders, and followers have `ready=1 cmd=MOVE` both while driving and while stalled. Go by `v`,
`pos` and `dest`:

| Reading | Followers' values |
| --- | --- |
| Waiting for formation | `v=0`, `stopped=0`, `dest` in mode `FORMATION_PLANNED` or `DoNotPlanFormation` and close to `pos`: the unit thinks that it is in its place. The leader has `v` around 2, `dest` in `LEADER_PLANNED` far away, and a growing `dlead` on the followers. |
| Holding position in combat | `beh=COMBAT` (or `STEALTH`), often `cmd=ATTACK`, `FIRE`, `ATTACKFIRE`, `HIDE` or `WAIT`, and `atgt` or `etgt` starting with `1@`. `beh=COMBAT` with both at `0` for minutes is a state left over from a contact, which fits a kill ending it. |
| Stuck planning a path | `v=0`, `dest` far from `pos` in a mode with `PLANNED` and the same in every line, `canmove=1`, `fuel` above 0, and `beh` not `COMBAT`. |
| Kept an old order | `dest` is at the target of an earlier command, and the `after:` line has the same `dest` as the `before:` line, although `wp` is `1/2` and the leader's `dest` changed. |
| Told to stand still | `stopped=1` or `cmd=STOP`: something, such as a mission script, used `doStop` or `commandStop`. Minerva never does. |
| Never got the order, not local | `local=0/<n>` and `dest=remote`: another machine runs the unit, so its log has to be looked at. If `wp` in the `after:` line is not at `1/<n>`, the group's waypoint was not switched either. A follower with a different `local` than its leader is suspicious in itself. |
| Cannot move | `canmove=0`, `fuel=0.00` or `life=INCAPACITATED`. A vehicle with no `drv=1` line has no living driver from the group. |

A kill is the trigger if, in more than one run, `v` of all followers leaves 0 in the first `tick`
after a `kill` line, and `beh`, `cmd` or `dest` changes with it. The snapshots are 10 s apart, so
they cannot show an exact delay.

What the log does not show needs the debug console: `isEngineOn`, `assignedVehicle`, `formLeader`
and `attackEnabled`. To see what gets a stalled group going, try another Move and
`(units _group) doFollow (leader _group)`, one at a time. Repeat with the same waypoints placed in
the editor, without Minerva, to tell an engine problem from ours.
