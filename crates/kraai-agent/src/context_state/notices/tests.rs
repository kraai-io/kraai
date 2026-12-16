use super::*;

#[test]
fn file_notices_come_first_and_each_section_change_gets_its_own_notice() {
    let files = vec![String::from(
        "a.rs was automatically closed because it no longer exists.",
    )];
    let sections = [
        SectionChange::changed("workspace-agents-md", "Workspace instructions"),
        SectionChange::added("mcp", "MCP server instructions"),
        SectionChange::removed("skills".into(), "The skills list".into()),
    ];
    assert_eq!(
        notifications(files, &sections),
        [
            "a.rs was automatically closed because it no longer exists.",
            "Workspace instructions changed; the version below replaces the earlier one.",
            "MCP server instructions was added.",
            "The skills list was removed; its instructions no longer apply.",
        ]
    );
}
