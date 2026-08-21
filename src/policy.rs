// ---------------------------------------------------------------------------
// Shell policy.
//
// Two modes, and each name says exactly what it does:
//
//   Unrestricted — run_command is offered, and nothing filters what it runs.
//   NoShell      — run_command is not offered at all.
//
// There is deliberately no middle mode. The application previously shipped "LAN-Only",
// which parsed command strings and refused the ones that looked like they
// reached a public host. It was removed because a string filter cannot see what
// a command actually does: `python script.py` passes any such filter, and the
// script it runs may do anything. Filtering command text is not a containment
// boundary, and presenting it as one invites putting real URLs and real secrets
// into commands on a guarantee that was never there.
//
// NoShell is a real boundary, but a narrow one — containment by absence of
// mechanism. With no process-spawning tool offered, the tools that remain are
// plain std::fs calls that open no socket. It stops the agent reaching the
// network by stopping it from running anything at all. It does not make the
// session airtight: the conversation still travels to the model provider, and
// writes still change your files.
//
// Genuine sandboxing — child processes with networking disabled at the OS level
// (WSL2 with no network, a container with --network none, a microVM) — is the
// standard answer and is NOT implemented here. Until it is, Unrestricted means
// unrestricted.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ShellPolicy {
    /// run_command is offered, and nothing filters what it runs.
    Unrestricted,
    /// No process-spawning tool is offered at all.
    NoShell,
}

impl ShellPolicy {
    /// Status-bar text. Describes the tool surface, which is all this controls.
    pub(crate) fn status_label(self) -> &'static str {
        match self {
            ShellPolicy::Unrestricted => "shell: on (unrestricted)",
            ShellPolicy::NoShell => "shell: off",
        }
    }
}

/// The policy a dispatched background agent runs under: always NoShell, whatever
/// the session allows.
///
/// A dispatched agent approves its own tool calls — no human sees them before
/// they run — so giving it a shell would let it execute commands the user was
/// never asked about. That is privilege escalation through delegation: the child
/// would hold authority the parent only held with a human standing behind it.
/// A sub-agent must never exceed its parent, so the shell stops at the boundary.
///
/// This takes the session policy and ignores it on purpose: the signature says
/// "whatever the session is, the answer is NoShell", and the test pins that for
/// every variant. Agents keep only read-only file tools, which spawn no process.
pub(crate) fn dispatched_agent_policy(_session: ShellPolicy) -> ShellPolicy {
    ShellPolicy::NoShell
}

// ---------------------------------------------------------------------------
// Runaway-cost limits.
//
// A dispatched agent is not one API call: it is a whole agentic session that
// loops until the model stops asking for tools, and it may dispatch again. Cost
// therefore scales as (fan-out ^ depth) x (turns per agent), and every one of
// those three factors was unbounded. That is the "unbounded agent loop" shape of
// Denial of Wallet, and it does not need an attacker — a model that decides to
// recursively decompose a task does it by accident, on the user's key.
//
// Depth is the important one: it turns an exponential into a constant. It is
// enforced by withholding the tool, the same absence-of-mechanism approach used
// for the shell, so an agent at the limit cannot even attempt to dispatch.
// ---------------------------------------------------------------------------

/// How deep a dispatch chain may go. Depth 0 is the interactive session and a
/// dispatched agent is depth 1, so at 1 only the session the user is talking to
/// can dispatch, and agents can never spawn agents.
pub(crate) const MAX_DISPATCH_DEPTH: u8 = 1;

/// Most agents a single dispatch call may start. Extra tasks are refused and
/// reported, never silently dropped.
pub(crate) const MAX_AGENTS_PER_DISPATCH: usize = 8;

/// Tool-call rounds one agentic session may take before it is cut off.
///
/// The interactive figure is a runaway brake, not a work budget: a human is
/// watching it spend and can stop it. 100 was tried and proved far too low — a
/// real refactoring campaign (survey, safety net, then extract-build-test-commit
/// per module) spent 100 rounds getting a third of the way through its plan and
/// was cut off mid-campaign. Agents keep a tight leash because nobody is
/// watching them.
pub(crate) const MAX_TURNS_INTERACTIVE: usize = 400;
pub(crate) const MAX_TURNS_AGENT: usize = 25;

/// Wall-clock ceiling on one dispatched agent, so an agent that never finishes
/// cannot hang the session that is waiting on it.
pub(crate) const AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Whether a session at this depth may dispatch further agents.
pub(crate) fn can_dispatch(depth: u8) -> bool {
    depth < MAX_DISPATCH_DEPTH
}

/// Tool-call rounds allowed at this depth.
pub(crate) fn max_turns(depth: u8) -> usize {
    if depth == 0 {
        MAX_TURNS_INTERACTIVE
    } else {
        MAX_TURNS_AGENT
    }
}
