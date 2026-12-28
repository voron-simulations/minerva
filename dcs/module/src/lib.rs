//! The shared library DCS loads with `require("minerva_dcs")`. Holds nothing but
//! what has to be in the library itself, so that everything else can be tested
//! without a plugin: see `dcs/AGENTS.md` for why this has to be a crate of its own.

/// Called once for every Lua state that requires the module. They all get the
/// same adapter, see [`minerva_dcs_adapter::bridge::global`].
#[mlua::lua_module(name = "minerva_dcs")]
fn open(lua: &mlua::Lua) -> mlua::Result<mlua::Table> {
    // Before the server can be started. Without it, not loading at all is better
    // than a crash when the mission ends.
    pin().map_err(|err| mlua::Error::runtime(format!("cannot stay loaded: {err}")))?;
    minerva_dcs_adapter::bridge::open(lua, minerva_dcs_adapter::bridge::global())
}

/// Keeps this library in the process for good. Lua unloads it when the last state
/// that required it is closed, but the server's threads go on running its code.
#[cfg(windows)]
fn pin() -> std::io::Result<()> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };

    static INSIDE_THIS_LIBRARY: u8 = 0;
    let mut handle = std::ptr::null_mut();
    // SAFETY: with FROM_ADDRESS the second argument is not read as a string but
    // only compared to the address ranges of loaded libraries, and `handle` is
    // valid for the write. Nothing is done with the handle afterwards, and pinning
    // again when another state loads the module has no effect.
    let pinned = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            (&raw const INSIDE_THIS_LIBRARY).cast(),
            &mut handle,
        )
    };
    if pinned == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// DCS only runs on Windows. Elsewhere the module is only loaded by tests.
#[cfg(not(windows))]
fn pin() -> std::io::Result<()> {
    Ok(())
}
