//! Minimal command-line helpers shared by the app's process modes (the C# CommandLine class).

/// True when `name` is one of the arguments (any case).
pub fn has(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg.eq_ignore_ascii_case(name))
}

/// The argument that follows `name`, if any.
pub fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg.eq_ignore_ascii_case(name))?;
    args.get(index + 1).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_switches_and_values() {
        let args: Vec<String> = ["--chkdsk-helper", "--SID", "S-1-5-18", "--task"].iter().map(|s| s.to_string()).collect();
        assert!(has(&args, "--Task"));
        assert_eq!(value(&args, "--sid"), Some("S-1-5-18"));
        assert_eq!(value(&args, "--task"), None);
        assert_eq!(value(&args, "--volume"), None);
    }
}
