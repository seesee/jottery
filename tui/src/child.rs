//! Starting other programs, and keeping passwords out of what they inherit.
//!
//! A password can be given in `JOTTERY_PASSWORD` and its two siblings. A child process
//! gets a copy of the environment, and so would the editor, its plugins, the pager and
//! whatever application the system opener picks. Two things stop that: the variables are
//! taken out of this process's environment as soon as it starts, and every child is
//! started through [`command`], which removes them again by name.

use std::ffi::OsStr;
use std::process::Command;
use std::sync::OnceLock;
use zeroize::Zeroizing;

/// The variables a password can arrive in.
pub const PASSWORD_VARS: [&str; 3] = ["JOTTERY_PASSWORD", "JOTTERY_ACCOUNT_PASSWORD", "JOTTERY_KEY_PASSWORD"];

static PASSWORDS: OnceLock<Vec<(&'static str, Zeroizing<String>)>> = OnceLock::new();

/// Read the password variables and remove them from the environment.
///
/// Called first thing in `main`, while there is one thread: changing the environment
/// with others running isn't safe.
pub fn take_passwords_from_environment() {
    PASSWORDS.get_or_init(|| {
        let mut taken = Vec::new();
        for name in PASSWORD_VARS {
            if let Ok(value) = std::env::var(name) {
                taken.push((name, Zeroizing::new(value)));
            }
            std::env::remove_var(name);
        }
        taken
    });
}

/// A password that was in the environment when the program started. Empty counts as unset.
pub fn password_from_environment(name: &str) -> Option<Zeroizing<String>> {
    PASSWORDS
        .get()?
        .iter()
        .find(|(var, value)| *var == name && !value.is_empty())
        .map(|(_, value)| value.clone())
}

/// A `Command` that will not hand the password variables to the program it starts.
/// Every child process is started through this.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for name in PASSWORD_VARS {
        command.env_remove(name);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "JOTTERY_CHILD_ENV_TEST";

    /// Not a test of its own: the test below runs this binary again with passwords in
    /// its environment and this as the only test, to see what a child of it is given.
    #[cfg(unix)]
    #[test]
    #[ignore = "run by a_child_process_is_not_given_the_passwords"]
    fn print_what_a_child_inherits() {
        if std::env::var_os(MARKER).is_none() {
            return;
        }
        let output = command("env").output().unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }

    #[cfg(unix)]
    #[test]
    fn a_child_process_is_not_given_the_passwords() {
        let mut this_binary = Command::new(std::env::current_exe().unwrap());
        this_binary
            .args(["--exact", "child::tests::print_what_a_child_inherits", "--ignored", "--nocapture"])
            .env(MARKER, "inherited");
        for name in PASSWORD_VARS {
            this_binary.env(name, "the-secret-value");
        }

        let output = this_binary.output().unwrap();
        let printed = String::from_utf8_lossy(&output.stdout);

        assert!(output.status.success(), "{printed}");
        // The child ran and did inherit the rest
        assert!(printed.contains(&format!("{MARKER}=inherited")), "{printed}");
        for name in PASSWORD_VARS {
            assert!(!printed.contains(name), "{name} reached a child process");
        }
        assert!(!printed.contains("the-secret-value"));
    }

    /// `Command::new` anywhere else is a child that inherits everything.
    #[test]
    fn every_child_process_is_started_through_this_module() {
        fn check(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path, found);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") || path.ends_with("child.rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                let code = source.split("#[cfg(test)]\nmod ").next().unwrap_or("");
                for (number, line) in code.lines().enumerate() {
                    if line.contains("Command::new(") && !line.trim_start().starts_with("//") {
                        found.push(format!("{}:{}: {}", path.display(), number + 1, line.trim()));
                    }
                }
            }
        }

        let mut found = Vec::new();
        check(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "use child::command instead:\n{}", found.join("\n"));
    }
}
