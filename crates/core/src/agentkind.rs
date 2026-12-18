//! Item 4-46: which coding agent labdesk runs, and what that agent can do.
//!
//! labdesk started with OMP only, and many features checked the agent's name ("omp"). Those
//! checks now ask the agent kind for one ability each, so a second agent (pi) can say yes or no
//! to every ability on its own. Any other program (the fake test agent, another ACP agent) has
//! none of these abilities, as before.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKind {
    /// oh-my-pi over ACP: one process for many sessions.
    Omp,
    /// The original pi coding agent (`pi --mode rpc`): one process per session.
    Pi,
    /// Antigravity CLI over ACP (`agy acp`, item 4-48): Gemini models.
    Agy,
    /// Item 4-52: one Codex app-server for many chat threads.
    Codex,
    /// Item 4-60: one Claude Code CLI child per chat in a shared bridge.
    Claude,
    /// Any other ACP agent, e.g. the fake agent in the tests.
    Other,
}

impl AgentKind {
    /// The kind for a short agent name as stored with each session ("omp", "pi", ...).
    pub fn from_name(name: &str) -> Self {
        if name.eq_ignore_ascii_case("omp") {
            AgentKind::Omp
        } else if name.eq_ignore_ascii_case("pi") {
            AgentKind::Pi
        } else if name.eq_ignore_ascii_case("agy") {
            AgentKind::Agy
        } else if name.eq_ignore_ascii_case("codex") {
            AgentKind::Codex
        } else if name.eq_ignore_ascii_case("claude") {
            AgentKind::Claude
        } else {
            AgentKind::Other
        }
    }

    /// The kind for the program labdesk starts, by its file name without extension.
    pub fn from_program(program: &Path) -> Self {
        // Split on both separators: a settings file written on Windows may be read elsewhere.
        let text = program.to_string_lossy();
        let file = text.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        if stem.is_empty() { AgentKind::Other } else { Self::from_name(stem) }
    }

    /// OMP reads labdesk's settings overlay through PI_CONFIG_FILES (tool rules, model roles,
    /// subagents, compaction), and the read-only overlay for reviewers and side chats.
    pub fn has_config_overlay(self) -> bool {
        self == AgentKind::Omp
    }

    /// labdesk's agent guide is passed on the command line on top of the agent's own prompt.
    pub fn takes_guide_args(self) -> bool {
        self == AgentKind::Omp
    }

    /// The bridge reads the guide file for each session. Codex uses thread developerInstructions.
    pub fn guide_env(self) -> Option<&'static str> {
        match self {
            AgentKind::Pi => Some("LABDESK_PI_GUIDE"),
            AgentKind::Codex => Some("LABDESK_CODEX_GUIDE"),
            AgentKind::Claude => Some("LABDESK_CLAUDE_GUIDE"),
            _ => None,
        }
    }

    /// labdesk's agent guide goes into each new session's `_meta` (agy's
    /// `antigravity.systemPrompt.append`, item 4-48).
    pub fn takes_guide_meta(self) -> bool {
        self == AgentKind::Agy
    }

    /// The short name a session of this kind is stored with.
    pub fn name(self) -> &'static str {
        match self {
            AgentKind::Omp => "omp",
            AgentKind::Pi => "pi",
            AgentKind::Agy => "agy",
            AgentKind::Codex => "codex",
            AgentKind::Claude => "claude",
            AgentKind::Other => "other",
        }
    }

    /// The agent can use OMP's task tool to start goal-loop subagents.
    pub fn has_subagents(self) -> bool {
        self == AgentKind::Omp
    }

    /// labdesk starts the goal loop's candidate workers on this agent. The fake test agent
    /// makes its own candidates.
    pub fn starts_candidate_workers(self) -> bool {
        matches!(self, AgentKind::Pi | AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// One agent process per session (labdesk-pi): a helper closes each question's session.
    pub fn process_per_session(self) -> bool {
        self == AgentKind::Pi
    }

    /// A model the agent lacks is refused instead of quietly replaced, so labdesk reports it
    /// (and a helper asks the main agent).
    pub fn refuses_unknown_models(self) -> bool {
        matches!(self, AgentKind::Pi | AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// Shell commands run without asking unless dangerous (user decision 2026-12-02, "모든 pi
    /// 세션이지 위험 명령에 대해서만"). OMP asks through its own approval mode.
    pub fn runs_safe_commands_unasked(self) -> bool {
        matches!(self, AgentKind::Pi | AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// Subagent writes are visible only in the agent's change journal (`changes.jsonl`).
    pub fn has_change_journal(self) -> bool {
        self == AgentKind::Omp
    }

    /// The conversation can be compacted on request (`/compact`; labdesk-pi turns it into pi's
    /// compact command).
    pub fn can_compact(self) -> bool {
        matches!(self, AgentKind::Omp | AgentKind::Pi | AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// The agent asks labdesk before each file change (pi through labdesk's extension), so the
    /// write guard decides before the change instead of stopping the turn after it.
    pub fn asks_before_writes(self) -> bool {
        matches!(self, AgentKind::Pi | AgentKind::Agy | AgentKind::Claude)
    }

    /// The agent writes some files without asking: a finished write is
    /// still checked against the protected folders.
    pub fn writes_workspace_unasked(self) -> bool {
        matches!(self, AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// The agent has its own model list, kept apart from the main one.
    pub fn has_own_models(self) -> bool {
        matches!(self, AgentKind::Agy | AgentKind::Codex | AgentKind::Claude)
    }

    /// The agent's skills can be listed from its command line or through its bridge.
    pub fn can_list_skills(self) -> bool {
        matches!(self, AgentKind::Omp | AgentKind::Pi | AgentKind::Agy | AgentKind::Codex)
    }

    /// The agent reports its version and updates itself from its command line (pi through
    /// labdesk-pi, and only when the user asks).
    pub fn can_self_update(self) -> bool {
        matches!(self, AgentKind::Omp | AgentKind::Pi | AgentKind::Agy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_names_and_programs() {
        assert_eq!(AgentKind::from_name("omp"), AgentKind::Omp);
        assert_eq!(AgentKind::from_name("OMP"), AgentKind::Omp);
        assert_eq!(AgentKind::from_name("pi"), AgentKind::Pi);
        assert_eq!(AgentKind::from_name("CODEX"), AgentKind::Codex);
        assert_eq!(AgentKind::from_program(Path::new("codex.exe")), AgentKind::Codex);
        assert_eq!(AgentKind::from_name("fake-acp-agent"), AgentKind::Other);
        assert_eq!(AgentKind::from_program(Path::new(r"C:\tools\omp.exe")), AgentKind::Omp);
        assert_eq!(AgentKind::from_program(Path::new("omp")), AgentKind::Omp);
        assert_eq!(AgentKind::from_program(Path::new("target/debug/fake-acp-agent.exe")), AgentKind::Other);
        assert_eq!(AgentKind::from_program(Path::new("/home/me/.bun/bin/omp")), AgentKind::Omp);
    }

    #[test]
    fn codex_chat_abilities() {
        let c = AgentKind::Codex;
        assert_eq!(c.name(), "codex");
        assert_eq!(c.guide_env(), Some("LABDESK_CODEX_GUIDE"));
        assert!(c.has_own_models() && c.refuses_unknown_models() && c.can_compact());
        assert!(c.runs_safe_commands_unasked() && c.writes_workspace_unasked() && !c.asks_before_writes());
        assert!(!c.process_per_session() && !c.has_subagents() && c.starts_candidate_workers());
        assert!(!c.has_config_overlay() && !c.takes_guide_args() && !c.takes_guide_meta());
        assert!(!c.has_change_journal() && c.can_list_skills() && !c.can_self_update());
    }

    #[test]
    fn omp_only_abilities() {
        for k in [AgentKind::Pi, AgentKind::Other] {
            assert!(!k.has_config_overlay() && !k.takes_guide_args() && !k.has_change_journal());
        }
        assert!(!AgentKind::Other.can_list_skills() && !AgentKind::Other.can_self_update());
        assert!(AgentKind::Pi.can_list_skills() && AgentKind::Pi.can_self_update());
        assert!(AgentKind::Pi.can_compact() && !AgentKind::Other.can_compact());
        assert!(AgentKind::Pi.asks_before_writes() && !AgentKind::Omp.asks_before_writes() && !AgentKind::Other.asks_before_writes());
        let o = AgentKind::Omp;
        assert!(o.has_config_overlay() && o.takes_guide_args() && o.has_change_journal());
        assert!(o.can_compact() && o.can_list_skills() && o.can_self_update());
    }

    #[test]
    fn claude_chat_abilities() {
        let c = AgentKind::Claude;
        assert_eq!(AgentKind::from_name("CLAUDE"), c);
        assert_eq!(AgentKind::from_program(Path::new("claude.exe")), c);
        assert_eq!(AgentKind::from_program(Path::new("claude")), c);
        assert_eq!(c.name(), "claude");
        assert_eq!(c.guide_env(), Some("LABDESK_CLAUDE_GUIDE"));
        assert!(c.has_own_models() && c.refuses_unknown_models() && c.can_compact());
        // Claude Code honors the user's own rules before asking labdesk.
        assert!(c.runs_safe_commands_unasked() && c.writes_workspace_unasked() && c.asks_before_writes());
        assert!(!c.process_per_session() && !c.has_subagents() && c.starts_candidate_workers());
        assert!(!c.has_config_overlay() && !c.takes_guide_args() && !c.takes_guide_meta());
        assert!(!c.has_change_journal() && !c.can_list_skills() && !c.can_self_update());
    }

    #[test]
    fn stage7_abilities() {
        let (o, p, x) = (AgentKind::Omp, AgentKind::Pi, AgentKind::Other);
        assert!(o.has_subagents() && !p.has_subagents() && !x.has_subagents());
        assert_eq!(p.guide_env(), Some("LABDESK_PI_GUIDE"));
        assert!(o.guide_env().is_none() && x.guide_env().is_none());
        assert!(p.process_per_session() && p.refuses_unknown_models() && p.runs_safe_commands_unasked() && p.starts_candidate_workers());
        let a = AgentKind::Agy;
        assert_eq!(AgentKind::from_name("agy"), a);
        assert_eq!(a.name(), "agy");
        assert!(a.takes_guide_meta() && a.asks_before_writes() && a.writes_workspace_unasked() && a.has_own_models());
        assert!(a.runs_safe_commands_unasked() && a.refuses_unknown_models() && a.starts_candidate_workers() && a.can_compact());
        assert!(!a.has_subagents() && !a.process_per_session() && !a.has_config_overlay() && a.guide_env().is_none());
        assert!(!p.takes_guide_meta() && !p.writes_workspace_unasked() && !p.has_own_models());
        for k in [o, x] {
            assert!(!k.process_per_session() && !k.refuses_unknown_models() && !k.runs_safe_commands_unasked() && !k.starts_candidate_workers());
        }
    }
}
