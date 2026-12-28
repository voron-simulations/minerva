//! The shared library DCS loads with `require("minerva_dcs")`. Holds nothing but
//! the entry point, so that everything else can be tested without a plugin: see
//! `dcs/AGENTS.md` for why this has to be a crate of its own.

/// Called once for every Lua state that requires the module. They all get the
/// same adapter, see [`minerva_dcs_adapter::bridge::global`].
#[mlua::lua_module(name = "minerva_dcs")]
fn open(lua: &mlua::Lua) -> mlua::Result<mlua::Table> {
    minerva_dcs_adapter::bridge::open(lua, minerva_dcs_adapter::bridge::global())
}
