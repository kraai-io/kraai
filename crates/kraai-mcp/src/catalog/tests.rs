use super::*;

fn tool(name: &str, description: &str) -> Tool {
    Tool::new(
        name.to_string(),
        description.to_string(),
        serde_json::Map::from_iter([
            (String::from("type"), json!("object")),
            (
                String::from("properties"),
                json!({"query": {"type": "string"}}),
            ),
            (String::from("required"), json!(["query"])),
        ]),
    )
}

#[test]
fn threshold_uses_utf8_bytes_of_the_complete_rendered_prompt() {
    let catalog = Catalog {
        servers: vec![("issues".into(), Arc::from([tool("search", "検索")]))],
    };
    let servers = json!([{"server": "issues", "description": "Issues"}]);
    let Some(full) = render(catalog.definitions(), servers.clone(), usize::MAX) else {
        panic!("missing prompt")
    };
    assert!(full.len() > full.chars().count());
    assert_eq!(
        render(catalog.definitions(), servers.clone(), full.len()),
        Some(full.clone())
    );
    let Some(deferred) = render(catalog.definitions(), servers, full.len() - 1) else {
        panic!("missing prompt")
    };
    assert!(deferred.contains("kraai-mcp search"));
    assert!(!deferred.contains("inputSchema"));
    assert!(full.contains("inputSchema"));
}

#[test]
fn deferred_prompt_stops_at_the_first_definition_over_budget() {
    let catalog = Catalog {
        servers: vec![
            ("a".into(), Arc::from([tool("search", "Find issues")])),
            ("b".into(), Arc::from([tool("open", "Open issue")])),
            ("c".into(), Arc::from([tool("close", "Close issue")])),
        ],
    };
    let servers = json!([{"server": "a"}, {"server": "b"}, {"server": "c"}]);
    let first = render(catalog.definitions().take(1), servers.clone(), usize::MAX).unwrap();
    let mut definitions = catalog.definitions();
    let deferred = render(&mut definitions, servers, first.len()).unwrap();
    assert!(deferred.contains("kraai-mcp search"));
    assert!(!deferred.contains("inputSchema"));
    assert_eq!(definitions.next().unwrap().server, "c");
}

#[test]
fn search_returns_schemas_and_disambiguates_server_names() {
    let catalog = Catalog {
        servers: vec![
            ("b".into(), Arc::from([tool("search", "Find issues")])),
            ("a".into(), Arc::from([tool("search", "Find issues")])),
        ],
    };
    let results = search(catalog.definitions(), "issues", 1, vec![]);
    assert_eq!(results["tools"][0]["server"], "a");
    assert_eq!(
        results["tools"][0]["inputSchema"]["required"],
        json!(["query"])
    );
    assert_eq!(results["has_more"], true);
}

#[test]
fn empty_configuration_adds_no_prompt() {
    assert!(render([], json!([]), 0).is_none());
}
