use super::*;

fn switched(switched: bool) -> ProfileTurn<'static> {
    ProfileTurn {
        name: "Review",
        switched,
    }
}

fn file_notice() -> Vec<String> {
    vec![String::from(
        "a.rs was automatically closed because it no longer exists.",
    )]
}

#[test]
fn a_profile_switch_reports_its_section_changes_once_among_unrelated_notices() {
    let sections = [
        SectionChange::removed("commands".into(), "The Kraai commands list".into()),
        SectionChange::removed("profile".into(), "The profile prompt".into()),
        SectionChange::changed("workspace-agents-md", "Workspace instructions"),
        SectionChange::changed("execution-context", "The execution context"),
        SectionChange::added("mcp", "MCP server instructions"),
    ];
    assert_eq!(
        notifications(file_notice(), &sections, &switched(true)),
        [
            "a.rs was automatically closed because it no longer exists.",
            "Switched to the Review profile, which changes the execution context, commands and \
             profile prompt.",
            "Workspace instructions changed; the version below replaces the earlier one.",
            "MCP server instructions was added.",
        ]
    );
}

#[test]
fn a_switch_that_changes_one_section_names_only_that_section() {
    let sections = [SectionChange::changed(
        "execution-context",
        "The execution context",
    )];
    assert_eq!(
        notifications(Vec::new(), &sections, &switched(true)),
        ["Switched to the Review profile, which changes the execution context."]
    );
    assert!(notifications(Vec::new(), &[], &switched(true)).is_empty());
}

#[test]
fn an_edited_profile_reports_its_changes_once() {
    let sections = [
        SectionChange::changed("commands", "The Kraai commands list"),
        SectionChange::changed("profile", "The profile prompt"),
    ];
    assert_eq!(
        notifications(Vec::new(), &sections, &switched(false)),
        ["The Review profile changed its commands and profile prompt."]
    );
    let prompt_only = [SectionChange::changed("profile", "The profile prompt")];
    assert_eq!(
        notifications(Vec::new(), &prompt_only, &switched(false)),
        ["The profile prompt changed; the version below replaces the earlier one."]
    );
}

#[test]
fn workspace_and_mcp_changes_are_not_reported_as_profile_changes() {
    let workspace = [
        SectionChange::changed("execution-context", "The execution context"),
        SectionChange::added("workspace-agents-md", "Workspace instructions"),
    ];
    assert_eq!(
        notifications(Vec::new(), &workspace, &switched(false)),
        [
            "The execution context changed; the version below replaces the earlier one.",
            "Workspace instructions was added.",
        ]
    );
    let mcp = [
        SectionChange::changed("commands", "The Kraai commands list"),
        SectionChange::added("mcp", "MCP server instructions"),
    ];
    assert_eq!(
        notifications(Vec::new(), &mcp, &switched(false)),
        [
            "The Kraai commands list changed; the version below replaces the earlier one.",
            "MCP server instructions was added.",
        ]
    );
}
