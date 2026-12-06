use agent_core::PermissionMode;

/// What one agent adds to ACP, or names its own way. `AcpDriver` speaks the
/// standard protocol and asks its dialect for the rest. Fields are added as
/// agents need them, not ahead of time.
#[derive(Debug)]
pub struct AcpDialect {
    /// The agent's id in the registry: models it offers carry it as their provider.
    pub id: &'static str,
    /// How the user knows the agent, in what Peregrine says of it.
    pub name: &'static str,
    /// The session mode the agent offers for each permission mode it has.
    pub modes: &'static [(PermissionMode, &'static str)],
    /// The method `authenticate` is called with, where the agent advertises it.
    pub auth_method: Option<&'static str>,
    /// Use `session/resume` where advertised rather than `session/load`, which replays the history.
    pub prefer_resume: bool,
    /// The read-only mode is the agent's own. Without it, read-only sessions are
    /// held in the agent's asking mode and the driver refuses every file write.
    pub native_read_only: bool,
    /// The restore error that says the agent's session no longer exists.
    pub session_lost: fn(&str) -> bool,
    /// The `_meta` key of `session_info_update` that reports the agent retrying its provider.
    pub retry_meta: Option<&'static str>,
    /// Refusing a request ends the agent's turn, rather than handing the refusal back to the model.
    pub denial_stops_turn: bool,
}

impl AcpDialect {
    pub fn mode_value(&self, mode: PermissionMode) -> Option<&'static str> {
        let mode = if mode == PermissionMode::ReadOnly && !self.native_read_only { PermissionMode::Ask } else { mode };
        self.modes.iter().find(|(entry, _)| *entry == mode).map(|(_, value)| *value)
    }

    pub fn mode_of(&self, value: &str) -> Option<PermissionMode> {
        self.modes.iter().find(|(_, entry)| *entry == value).map(|(mode, _)| *mode)
    }
}
