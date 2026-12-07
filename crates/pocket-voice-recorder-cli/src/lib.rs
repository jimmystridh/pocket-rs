//! The `pocket` command line. The binary is a thin wrapper around [`run`]; this library
//! exists so the commands can be tested in-process against a simulated device. It is not
//! a stable API: use the `pocket-voice-recorder` crate instead.

#![doc(hidden)]

/// The clap definition of the `pocket` command, for generated docs and completions.
pub fn command() -> clap::Command {
    clap::Command::new("pocket")
}
