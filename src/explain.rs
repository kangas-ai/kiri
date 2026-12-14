//! Live diagnostics only. Never interpret build output as a trusted decision.
use crate::Request;
use anyhow::Result;

pub fn parse(mut args: Vec<String>) -> Result<(bool, Request)> {
    let index = usize::from(args.first().is_some_and(|s| s == "kiri"));
    let explain = args.get(index).is_some_and(|s| s == "explain");
    if explain {
        args.remove(index);
    }
    Ok((explain, Request::parse(args)?))
}

pub fn decision(hit: bool, writer: bool, units: bool) -> &'static str {
    match (hit, writer, units) {
        (true, _, _) => "Final entry found; verify and restore outputs without compiling or visiting intermediate units.",
        (false, false, _) => "Final entry missing; read-only policy forbids compilation.",
        (false, true, true) => "Final entry missing; resolve units. No evidence of which input changed.",
        (false, true, false) => "Final entry missing; build the group with Cargo. No evidence of which input changed.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explain_preserves_recipe_and_package_selection() {
        let args = ["kiri", "test", "--package", "fixture", "--lib"]
            .map(String::from)
            .to_vec();
        let (plain, original) = parse(args.clone()).unwrap();
        let mut with = args;
        with.insert(1, "explain".into());
        let (enabled, request) = parse(with).unwrap();
        assert!(!plain && enabled);
        assert_eq!(
            serde_json::to_vec(&original).unwrap(),
            serde_json::to_vec(&request).unwrap()
        );
        assert!(parse(vec!["explain".into()]).is_err());
    }

    #[test]
    fn explain_distinguishes_policy_from_planning() {
        assert!(decision(false, false, true).contains("forbids"));
        assert!(decision(false, true, true).contains("resolve units"));
        assert!(decision(false, true, false).contains("group"));
        assert_eq!(decision(true, false, true), decision(true, true, false));
    }
}
