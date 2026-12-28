# Minerva for DCS World (experimental)

Lets other programs read a running DCS mission and command its units over gRPC.

**This has never run in DCS.** It was only tested against a mock written from public
documentation, and may crash the game. Make a backup of your Saved Games folder first, and do
not use it on a server that matters to you.

Close DCS, extract the whole package, and run in PowerShell from its folder:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

Run it again after every DCS update, as updates undo part of the installation. `-Verify` checks
an installation, `-Uninstall` removes it, and `-WhatIf` only shows what would be done.

Everything else is in the
[documentation](https://github.com/voron-simulations/minerva/blob/main/docs/dcs.md):
configuration, what to expect in the log, and the list of things to try first. Licensed under
the [MIT License](https://github.com/voron-simulations/minerva/blob/main/LICENSE).
