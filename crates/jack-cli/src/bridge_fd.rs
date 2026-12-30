//! `--bridge-fd <n>`: serve the session stream on a descriptor the launching process handed over.
//!
//! A local supervisor creates a socketpair, starts Jack with one end and keeps the other. It then
//! speaks `herdr-agent-stream/1` on its end and answers this session's permission prompts and
//! questions. Holding the descriptor is the permission: there is no path to connect to and no name
//! to fake.
//!
//! What a supervisor must do:
//!
//! * Say `hello` with `from_seq: 0`. A prompt can be raised before `hello` arrives, and only the
//!   replay delivers it. A replay also repeats prompts that were already resolved, each followed by
//!   its `*_resolved`.
//! * Keep its own end out of Jack: create the pair close-on-exec and pass only Jack's end. A process
//!   that holds the supervisor's end can answer every prompt, and Jack's children inherit whatever
//!   else was left open in Jack.
//! * Close its copy of Jack's end, so that it sees end of file when Jack exits.
//! * Keep a terminal pane's own variables (`HERDR_PANE_ID`, `HERDR_BIN_PATH`) out of Jack's
//!   environment. Jack refuses the flag when they are set.
//!
//! When the connection ends, for whatever reason, pending prompts are denied and so is every later
//! one. The session itself goes on until stdin ends.

use crate::Cli;
#[cfg(unix)]
use std::os::{fd::FromRawFd as _, unix::net::UnixStream};

/// The options a launch with `--bridge-fd` may carry, by argument id: the ones a held session takes.
///
/// A list of what is allowed, so that an option added later is refused until somebody decides that
/// it belongs here.
#[cfg(unix)]
const ALLOWED: &[&str] = &[
    "bridge_fd",
    "print",
    "output_format",
    "input_format",
    "replay_user_messages",
    "verbose",
    "debug",
    "debug_file",
    "disable_slash_commands",
    "model",
    "system_prompt",
    "append_system_prompt",
    "allowed_tools",
    "disallowed_tools",
    "include_hook_events",
    "include_partial_messages",
    "json_schema",
    "effort",
    "max_turns",
    "timeout",
    "fallback_model",
    "provider",
    "name",
    "add_dir",
    "add_write_dir",
    "resident_stats",
    "settings",
    "mcp_config",
    "plugin_dir",
    "setting_sources",
    "strict_mcp_config",
    "messaging_socket_path",
    "permission_mode",
    "no_guardrails",
    "allow_no_guardrails",
    "continue_",
    "resume",
    "session_id",
    "fork_session",
    "no_session_persistence",
];

/// The checked descriptor, not served yet.
pub struct Bridge {
    #[cfg(unix)]
    stream: UnixStream,
}

impl Bridge {
    /// Take the descriptor `--bridge-fd` names, or `None` without the flag.
    ///
    /// Must run before the async runtime exists: the runtime opens sockets of its own, and a number
    /// the supervisor got wrong could then name one of them.
    ///
    /// An `Err` is the one line to print. Nothing has been started by then.
    pub fn claim(cli: &Cli) -> Result<Option<Self>, String> {
        match cli.bridge_fd.as_slice() {
            [] => Ok(None),
            [value] => Self::check(value, cli)
                .map(Some)
                .map_err(|reason| format!("error: --bridge-fd: {reason}")),
            _ => Err("error: --bridge-fd: given more than once".into()),
        }
    }

    #[cfg(unix)]
    fn check(value: &str, cli: &Cli) -> Result<Self, String> {
        let fd = descriptor(value)?;
        check_launch(cli, &clap_matches()?)?;
        // SAFETY: `descriptor` found it open and a connected stream socket. The launching process
        // passed it for this one use, so nothing else in this process owns it.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        // Before any child exists. A shell, hook or MCP server that inherited this end could get its
        // own command approved: not by answering Jack, but by showing the supervisor a harmless
        // prompt under the id of the real one. It could also read the answers before Jack does.
        close_on_exec(fd)?;
        // The other side of a socketpair may have been made non-blocking together with this one,
        // and the stream is served with blocking reads.
        stream
            .set_nonblocking(false)
            .map_err(|e| format!("descriptor {fd} cannot be made blocking: {e}"))?;
        Ok(Self { stream })
    }

    #[cfg(not(unix))]
    fn check(_value: &str, _cli: &Cli) -> Result<Self, String> {
        Err("not available on this platform: it needs a Unix socket".into())
    }

    /// Start serving, as `session`.
    #[cfg(unix)]
    pub fn serve(self, session: &str) -> std::io::Result<crate::herdr_launch::StreamPublisher> {
        jack_herdr::server::Producer::serve_inherited(self.stream, "jack", session)
            .map(crate::herdr_launch::StreamPublisher::new)
    }

    /// Never reached: [`Self::claim`] refuses the flag on this target.
    #[cfg(not(unix))]
    pub fn serve(self, session: &str) -> std::io::Result<crate::herdr_launch::StreamPublisher> {
        jack_herdr::server::Producer::serve_inherited("jack", session)
            .map(crate::herdr_launch::StreamPublisher::new)
    }
}

/// The parsed arguments with their sources, which the derived struct does not keep.
#[cfg(unix)]
fn clap_matches() -> Result<clap::ArgMatches, String> {
    <Cli as clap::CommandFactory>::command()
        .try_get_matches()
        .map_err(|_| "the arguments could not be read again".into())
}

/// Refuse every launch but a held session outside a pane.
#[cfg(unix)]
fn check_launch(cli: &Cli, matches: &clap::ArgMatches) -> Result<(), String> {
    if let Some(name) = matches.subcommand_name() {
        return Err(format!("cannot be used with the `{name}` command"));
    }
    if let Some(other) = first_refused(matches) {
        return Err(format!("cannot be used with {other}"));
    }
    // Prompts, questions and interrupts are routed only in a held session.
    if cli.input_format.as_deref() != Some("stream-json")
        || cli.output_format.as_deref() != Some("stream-json")
    {
        return Err("needs --input-format stream-json and --output-format stream-json".into());
    }
    if !cfg!(feature = "live-transport") {
        return Err(
            "this build was compiled without the live provider transport; rebuild with \
             `--features live-transport`"
                .into(),
        );
    }
    // The pane's viewer would be a second driver, and a closed descriptor could then no longer mean
    // that nobody is left to answer.
    for key in ["HERDR_PANE_ID", "HERDR_BIN_PATH"] {
        if std::env::var_os(key).is_some_and(|value| !value.is_empty()) {
            return Err(format!("cannot be used inside a pane: {key} is set"));
        }
    }
    Ok(())
}

/// The first argument on the command line that [`ALLOWED`] does not name.
#[cfg(unix)]
fn first_refused(matches: &clap::ArgMatches) -> Option<String> {
    <Cli as clap::CommandFactory>::command()
        .get_arguments()
        .filter(|arg| !ALLOWED.contains(&arg.get_id().as_str()))
        .find(|arg| {
            matches.value_source(arg.get_id().as_str())
                == Some(clap::parser::ValueSource::CommandLine)
        })
        .map(|arg| match arg.get_long() {
            Some(long) => format!("--{long}"),
            None => "a prompt argument: a held session reads its prompts from stdin".into(),
        })
}

/// The descriptor `value` names, if it is an open, connected Unix stream socket.
#[cfg(unix)]
fn descriptor(value: &str) -> Result<libc::c_int, String> {
    let fd = value
        .parse::<libc::c_int>()
        .ok()
        .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| format!("'{value}' is not a descriptor number"))?;
    if fd <= 2 {
        return Err(format!(
            "descriptor {fd} is a standard stream; pass a socket above 2"
        ));
    }
    // SAFETY: `F_GETFD` only reads the descriptor's flags, and fails on a number that is not open.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Err(format!("descriptor {fd} is not open"));
    }
    match socket_type(fd) {
        Err(_) => return Err(format!("descriptor {fd} is not a socket")),
        Ok(kind) if kind != libc::SOCK_STREAM => {
            return Err(format!("descriptor {fd} is not a stream socket"))
        }
        Ok(_) => {}
    }
    if address_family(fd, libc::getsockname).ok() != Some(libc::AF_UNIX) {
        return Err(format!("descriptor {fd} is not a Unix socket"));
    }
    // A listening socket has no peer either.
    if address_family(fd, libc::getpeername).is_err() {
        return Err(format!("descriptor {fd} is not connected"));
    }
    Ok(fd)
}

/// The kind of socket `fd` is, or an error when it is not one.
#[cfg(unix)]
fn socket_type(fd: libc::c_int) -> std::io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` is a correctly sized out-buffer and `len` its byte length.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            std::ptr::addr_of_mut!(value).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(value)
}

/// The address family `getsockname` or `getpeername` reports for `fd`.
#[cfg(unix)]
fn address_family(
    fd: libc::c_int,
    query: unsafe extern "C" fn(
        libc::c_int,
        *mut libc::sockaddr,
        *mut libc::socklen_t,
    ) -> libc::c_int,
) -> std::io::Result<libc::c_int> {
    // SAFETY: `sockaddr_storage` is plain integers, so a zeroed value is valid.
    let mut addr: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `addr` is large enough for every address family and `len` is its byte length.
    if unsafe { query(fd, std::ptr::addr_of_mut!(addr).cast(), &mut len) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(libc::c_int::from(addr.ss_family))
}

/// Keep `fd` out of every program this process starts.
#[cfg(unix)]
fn close_on_exec(fd: libc::c_int) -> Result<(), String> {
    // SAFETY: both calls only read and set the flags of a descriptor found open above.
    let rc = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            flags
        } else {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC)
        }
    };
    if rc < 0 {
        return Err(format!(
            "descriptor {fd} cannot be made close-on-exec: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    fn refused(args: &[&str]) -> Option<String> {
        let argv = ["jack", "--bridge-fd", "9"].iter().chain(args);
        let matches = Cli::command()
            .try_get_matches_from(argv)
            .unwrap_or_else(|e| panic!("{args:?} must parse: {e}"));
        first_refused(&matches)
    }

    /// Every option outside the list is refused, whatever it is called, so one added later is too.
    #[test]
    fn an_option_that_is_not_listed_is_refused() {
        let command = Cli::command();
        let mut checked = 0;
        for arg in command.get_arguments() {
            let Some(long) = arg.get_long() else { continue };
            if ALLOWED.contains(&arg.get_id().as_str()) || matches!(long, "help") {
                continue;
            }
            let flag = format!("--{long}");
            let takes_value = arg.get_action().takes_values();
            let mut args = vec![flag.as_str()];
            if takes_value {
                args.push("1");
            }
            assert_eq!(refused(&args), Some(flag.clone()), "{flag}");
            checked += 1;
        }
        assert!(checked > 20, "only {checked} options were checked");
    }

    #[test]
    fn a_prompt_argument_is_refused() {
        assert!(refused(&["do it"]).is_some_and(|other| other.starts_with("a prompt")));
    }

    #[test]
    fn a_held_launch_with_session_options_is_not_refused() {
        assert_eq!(
            refused(&[
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "m",
                "--add-dir",
                "a",
                "b",
            ]),
            None
        );
    }

    /// A misspelt id in the list would refuse a working option.
    #[test]
    fn every_listed_id_is_an_argument() {
        let command = Cli::command();
        for id in ALLOWED {
            assert!(
                command.get_arguments().any(|arg| arg.get_id() == id),
                "`{id}` is not an argument of the command line"
            );
        }
    }

    #[test]
    fn a_claimed_descriptor_is_close_on_exec() {
        use std::os::fd::AsRawFd as _;
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let fd = ours.as_raw_fd();
        // SAFETY: `fd` is open for the whole test.
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        assert_eq!(descriptor(&fd.to_string()), Ok(fd));
        close_on_exec(fd).unwrap();
        // SAFETY: as above.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
    }
}
