# AGENTS.md

DCS World adapter for `minerva-server`: two Lua scripts that DCS runs and a native Lua module
they load. File paths are relative to this directory; `cargo` commands run from the repo root.
What the adapter reports and how it carries out commands: `../docs/dcs.md`.

Nobody here has DCS. The adapter has only run against a mock written from public
documentation. Do not state anything about the game as fact unless the documentation says so;
otherwise add it to the list of unconfirmed facts in `../docs/dcs.md`.

## Rules

- **Lua takes no decisions.** It reads engine objects into flat tables, applies ready-made task
  tables under `pcall` and reports back. Ids, categories, diffing, tasks, patrol loops, expiry
  and pacing are Rust. `src/bridge.rs` is the only Rust file that knows about Lua.
- **Do not read or copy DCS-gRPC**, which is AGPL-3.0 while this repo is MIT. Work from the
  Hoggit wiki and Eagle Dynamics' own documentation.
- **Threads:** the gRPC threads only push into `OrderQueue`. Everything else runs on the
  simulation thread, and no Lua value may leave it. A sink must never take the adapter's
  `running` lock: the dispatcher calls it with its own lock held, and the simulation thread
  takes the two in the opposite order.
- **Nothing may escape `lua/minerva-mission.lua`.** It runs before the block in
  `MissionScripting.lua` that takes `os`, `io` and `lfs` away from missions, and an error would
  stop that block from running. Capture whatever that block removes while the file loads.
- **At most 64 groups are published or removed per tick**, and per 50 ms of real time
  (`src/budget.rs`), so that a burst does not abort subscribers.
- **One bad value must not affect anything else.** Lists that come from the engine or from
  clients are converted item by item, and a failure is reported for that item only.
- `unwrap`/`expect` are denied by clippy: a panic could take DCS down. Tests use the `expect`
  helpers in `tests/common/mod.rs`.

## Two crates, two sources of Lua

`mlua` has to get Lua 5.1 from somewhere, and a build can only pick one place:

- The tests embed a Lua of their own (`vendored`, a dev-dependency of `minerva-dcs`).
- The plugin has to use the Lua inside the DCS process (`module`, a dependency of
  `minerva-dcs-module` in `module/`).

Cargo merges the features of everything it builds in one invocation, and `mlua` refuses the
combination. Hence:

- The module is a crate of its own and holds only the entry point.
- Pass `--exclude minerva-dcs-module` along with `--workspace`, always.
- `minerva-dcs` only builds together with its dev-dependencies (`cargo test`, `--all-targets`).
  A plain `cargo build -p minerva-dcs` looks for a system-wide Lua. The root
  `default-members` therefore leaves both crates out.
- The library is called `minerva_dcs_adapter`, because `require("minerva_dcs")` fixes the name
  of the loadable one.

## Testing

```sh
cargo test -p minerva-dcs          # also prints the line coverage of the Lua files
cargo bench -p minerva-dcs
cargo clippy -p minerva-dcs-module --all-targets -- -D warnings
cargo build -p minerva-dcs-module
lua5.1 dcs/module/tests/load.lua target/debug   # loads the built module; needs Linux
(cd dcs && luacheck lua tests/common module/tests)
```

- `tests/adapter.rs` runs the shipped Lua files against `tests/common/dcs_mock.lua` and talks
  to the server they start through a tonic client. A test lets simulation time pass with
  `Sim::run`; nothing happens in between.
- The mock records every use of an API it does not define, even inside a `pcall`, and the test
  fails. It also rejects malformed tasks and orders to groups that just spawned. When a script
  needs more of DCS, add it to the mock after checking the documentation.
- In the mock, `os.clock` only moves with `mock.speed` and the costs a test sets, so pacing does
  not depend on the machine.
- Tests listen on port 0 through a configuration file of their own. Unset
  `MINERVA_LISTEN_ADDR` before running them, since it overrides that.
