//! The tier grammar: one privilege level per tool call, selected by the
//! first token of the command string.
//!
//!     <cmd>                            the pen (default; no approval)
//!     sandbox <cmd>                    the project's container
//!     local [--reason <text>] [--] <cmd>   host, current user (approval)
//!     root  [--reason <text>] [--] <cmd>   host, root (approval)
//!
//! Only `user`/`sudo` parse options (`--reason`, `--`); any other option
//! is a grammar error — the tier IS the privilege. In the pen and sandbox
//! tiers everything is opaque: `foo --reason bar` is just a command.

/// The four privilege tiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// Bare command: the bwrap pen (host ro, project rw, no network).
    Pen,
    /// `sandbox <cmd>`: the project's provisioned container.
    Sandbox,
    /// `local <cmd>`: the host as the current user, human-approved.
    Local,
    /// `root <cmd>`: the host as root, human-approved + local sudo prompt.
    Root,
}

/// A parsed command: tier + the opaque command + the optional reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub tier: Tier,
    /// The command to run, opaque (pipes, redirects, all of it).
    pub command: String,
    /// The `--reason` text (local/root tiers only).
    pub reason: Option<String>,
}

/// A grammar error with a message that teaches the grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrammarError(String);

impl std::fmt::Display for GrammarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GrammarError {}

fn err(what: &str, problem: &str, usage: &str) -> GrammarError {
    GrammarError(format!("grammar error: '{what}' {problem} — {usage}"))
}

/// Bash's IFS: space, tab, newline.
fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

/// Parse the command string into a tier + opaque command + optional reason.
pub fn parse(input: &str) -> Result<Parsed, GrammarError> {
    if input.trim_start_matches(is_ws).is_empty() {
        return Err(err(
            "agent-shell",
            "empty command",
            "usage: agent-shell -c <command>",
        ));
    }
    let trimmed = input.trim_start_matches(is_ws);
    let (first, rest) = match trimmed.split_once(is_ws) {
        Some((first, rest)) => (first, rest.trim_start_matches(is_ws)),
        None => (trimmed, ""),
    };
    match first {
        "sandbox" => {
            if rest.is_empty() {
                return Err(err(
                    "sandbox",
                    "requires a command",
                    "usage: sandbox <command>",
                ));
            }
            Ok(Parsed {
                tier: Tier::Sandbox,
                command: rest.to_owned(),
                reason: None,
            })
        }
        "local" | "root" => {
            let tier = if first == "local" {
                Tier::Local
            } else {
                Tier::Root
            };
            let usage = format!("usage: {first} [--reason <text>] [--] <command>");
            let mut rest = rest;
            let mut reason = None;
            let mut command = "";
            loop {
                if rest.is_empty() {
                    break;
                }
                if let Some(after) = rest.strip_prefix("--reason") {
                    if !after.is_empty() && !after.starts_with(is_ws) {
                        return Err(err(
                            first,
                            "takes no options other than --reason (the tier is the privilege)",
                            &usage,
                        ));
                    }
                    let after = after.trim_start_matches(is_ws);
                    if after.is_empty() {
                        return Err(err(first, "--reason requires a value", &usage));
                    }
                    let (value, command_rest) = read_arg(after)
                        .ok_or_else(|| err(first, "malformed --reason value", &usage))?;
                    reason = Some(value);
                    rest = command_rest.trim_start_matches(is_ws);
                    continue;
                }
                if let Some(after) = rest.strip_prefix("--") {
                    if !after.is_empty() && !after.starts_with(is_ws) {
                        return Err(err(
                            first,
                            "takes no options other than --reason (the tier is the privilege)",
                            &usage,
                        ));
                    }
                    command = after.trim_start_matches(is_ws);
                    break;
                }
                if rest.starts_with('-') {
                    return Err(err(
                        first,
                        "takes no options other than --reason (the tier is the privilege)",
                        &usage,
                    ));
                }
                command = rest;
                break;
            }
            if command.is_empty() {
                return Err(err(first, "requires a command", &usage));
            }
            Ok(Parsed {
                tier,
                command: command.to_owned(),
                reason,
            })
        }
        _ => Ok(Parsed {
            tier: Tier::Pen,
            command: input.to_owned(),
            reason: None,
        }),
    }
}

/// Read one bash-style argument from `s` (no leading whitespace).
/// Returns (argument, remainder); None on an unterminated quote.
///
/// Quote semantics (bash): '...' is literal; "..." with backslash escapes
/// for " \ $ ` and line continuation; a backslash outside quotes escapes
/// the next character.
fn read_arg(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => return Some((out, &s[i..])),
            '\'' => {
                let mut closed = false;
                for (_, d) in chars.by_ref() {
                    if d == '\'' {
                        closed = true;
                        break;
                    }
                    out.push(d);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                let mut closed = false;
                while let Some((_, d)) = chars.next() {
                    match d {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some((_, e)) if matches!(e, '"' | '\\' | '$' | '`') => out.push(e),
                            Some((_, '\n')) => {}
                            Some((_, e)) => {
                                out.push('\\');
                                out.push(e);
                            }
                            None => return None,
                        },
                        d => out.push(d),
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => match chars.next() {
                Some((_, e)) => out.push(e),
                None => return None,
            },
            c => out.push(c),
        }
    }
    Some((out, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(tier: Tier, command: &str, reason: Option<&str>) -> Parsed {
        Parsed {
            tier,
            command: command.to_owned(),
            reason: reason.map(str::to_owned),
        }
    }

    #[test]
    fn pen_is_the_default() {
        assert_eq!(parse("ls -la").unwrap(), ok(Tier::Pen, "ls -la", None));
        assert_eq!(parse("  ls").unwrap(), ok(Tier::Pen, "  ls", None));
        assert_eq!(
            parse("--reason \"x\" ls").unwrap(),
            ok(Tier::Pen, "--reason \"x\" ls", None)
        );
        assert_eq!(
            parse("echo a | grep a && true").unwrap(),
            ok(Tier::Pen, "echo a | grep a && true", None)
        );
    }

    #[test]
    fn sandbox_takes_an_opaque_command() {
        assert_eq!(parse("sandbox ls").unwrap(), ok(Tier::Sandbox, "ls", None));
        assert_eq!(
            parse("sandbox npm run build").unwrap(),
            ok(Tier::Sandbox, "npm run build", None)
        );
        assert_eq!(
            parse("sandbox --reason \"x\" ls").unwrap(),
            ok(Tier::Sandbox, "--reason \"x\" ls", None)
        );
        assert!(parse("sandbox").is_err());
    }

    #[test]
    fn local_and_root_basics() {
        assert_eq!(parse("local make").unwrap(), ok(Tier::Local, "make", None));
        assert_eq!(
            parse("root systemctl restart nginx").unwrap(),
            ok(Tier::Root, "systemctl restart nginx", None)
        );
        assert!(parse("local").is_err());
        assert!(parse("root").is_err());
    }

    #[test]
    fn reason_flag() {
        let p = parse(r#"local --reason "fix the build" make"#).unwrap();
        assert_eq!(p, ok(Tier::Local, "make", Some("fix the build")));
        let p = parse("local --reason 'node 22 + deps' sandbox-provision .sandbox/Containerfile")
            .unwrap();
        assert_eq!(
            p,
            ok(
                Tier::Local,
                "sandbox-provision .sandbox/Containerfile",
                Some("node 22 + deps")
            )
        );
        let p =
            parse(r#"root --reason "reboot the disk array" mdadm --assemble /dev/md0 /dev/sdb"#)
                .unwrap();
        assert_eq!(
            p,
            ok(
                Tier::Root,
                "mdadm --assemble /dev/md0 /dev/sdb",
                Some("reboot the disk array")
            )
        );
        let p = parse(r#"local --reason "" true"#).unwrap();
        assert_eq!(p, ok(Tier::Local, "true", Some("")));
        let p = parse(r"local --reason a\ b make").unwrap();
        assert_eq!(p, ok(Tier::Local, "make", Some("a b")));
    }

    #[test]
    fn dash_dash_terminates_options() {
        assert_eq!(
            parse("local -- make").unwrap(),
            ok(Tier::Local, "make", None)
        );
        assert_eq!(
            parse("local -- -e bash").unwrap(),
            ok(Tier::Local, "-e bash", None)
        );
        assert_eq!(
            parse(r#"local --reason "x" -- -e bash"#).unwrap(),
            ok(Tier::Local, "-e bash", Some("x"))
        );
        assert_eq!(
            parse("root -- systemctl list-units").unwrap(),
            ok(Tier::Root, "systemctl list-units", None)
        );
    }

    #[test]
    fn unknown_options_are_grammar_errors() {
        for cmd in [
            "root -u root whoami",
            "root -E ls",
            "local -x ls",
            "local --weird ls",
            "root --reasonfoo ls",
        ] {
            let e = parse(cmd).unwrap_err();
            assert!(e.to_string().contains("no options"), "{cmd}: {e}");
        }
    }

    #[test]
    fn malformed_reason() {
        for cmd in [
            "local --reason",
            "local --reason \"unterminated",
            "local --reason 'unterminated",
        ] {
            assert!(parse(cmd).is_err(), "{cmd}");
        }
    }

    #[test]
    fn empty_command() {
        assert!(parse("").is_err());
        assert!(parse("   ").is_err());
        assert!(parse("\n\t").is_err());
    }
}
