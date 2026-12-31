use super::{message_referenced, only_associated_session};
use kraai_types::SessionId;
use rusqlite::{Connection, params};

const HISTORIES: u64 = 1500;
const MESSAGES: u64 = 8;

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(include_str!("../schema.sql"))
        .unwrap();
    connection
}

fn add_session(connection: &Connection, id: u64, tip: Option<&str>) {
    connection
        .execute(
            "INSERT INTO sessions(id, data, tip_id) VALUES (?1, '{}', ?2)",
            params![format!("session-{id}"), tip],
        )
        .unwrap();
}

fn add_record(connection: &Connection, kind: &str, id: &str, data: &str) {
    connection
        .execute(
            "INSERT INTO records(kind, id, data) VALUES (?1, ?2, ?3)",
            [kind, id, data],
        )
        .unwrap();
}

fn with_parent(parent: Option<&str>) -> String {
    serde_json::json!({ "parent_id": parent }).to_string()
}

#[test]
fn an_unreadable_fork_id_prevents_a_local_tip_write() {
    let mut connection = database();
    add_session(&connection, 0, Some("tip"));
    connection
        .execute_batch(
            "INSERT INTO sessions(id, data, tip_id) VALUES (NULL, '{}', 'tip');
         INSERT INTO records(kind, id, session_id, data)
         VALUES ('message', 'tip', 'session-0', '{}');",
        )
        .unwrap();
    let transaction = connection.transaction().unwrap();
    let leases = super::LeaseTokens::default();
    assert!(!super::update_local_tip(&transaction, &leases, "tip", "{}").unwrap());
    assert!(super::assert_message_owners(&transaction, &leases, "tip", None).is_err());
}

#[test]
fn exclusive_writes_can_skip_a_walk_only_for_one_live_association() {
    let connection = database();
    let session = SessionId::new("session-0");
    let can_skip = |id| only_associated_session(&connection, id, &session).unwrap();
    assert!(!can_skip("new"));

    add_session(&connection, 0, Some("tip"));
    add_record(&connection, "message", "root", &with_parent(None));
    add_record(&connection, "message", "tip", &with_parent(Some("root")));
    assert!(can_skip("root"));

    add_session(&connection, 1, Some("other"));
    assert!(can_skip("new"));
    assert!(can_skip("tip"));
    assert!(!can_skip("root"));

    for stored in ["session-1", "invalid id"] {
        connection
            .execute(
                "UPDATE records SET session_id = ?1 WHERE id = 'tip'",
                [stored],
            )
            .unwrap();
        assert!(!can_skip("tip"));
    }
}

fn reached_from_a_tip(connection: &Connection, id: &str) -> rusqlite::Result<bool> {
    connection
        .prepare_cached(
            "WITH RECURSIVE history(id) AS (
                SELECT tip_id FROM sessions WHERE tip_id IS NOT NULL
                UNION SELECT json_extract(records.data, '$.parent_id')
                    FROM records JOIN history ON records.id = history.id
                    WHERE records.kind = 'message'
                    AND json_extract(records.data, '$.parent_id') IS NOT NULL
            ) SELECT EXISTS(SELECT 1 FROM history WHERE id = ?1)",
        )?
        .query_row([id], |row| row.get(0))
}

#[test]
fn walking_down_agrees_with_walking_up_from_every_tip() {
    let connection = database();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut referenced, mut unreferenced, mut undecidable) = (0, 0, 0);
    for history in 0..HISTORIES {
        connection
            .execute_batch("DELETE FROM records; DELETE FROM sessions")
            .unwrap();
        let mut described = Vec::new();
        for message in 0..MESSAGES {
            let id = format!("m{message}");
            let data = match random.below(24) {
                0 | 1 => continue,
                2 if history % 2 == 0 => ["", "{", "{\"parent_id\":\"m0\""]
                    [usize::try_from(random.below(3)).unwrap()]
                .to_owned(),
                3 => "{}".to_owned(),
                4 => with_parent(None),
                5 | 6 => with_parent(Some(&format!("m{}", random.below(MESSAGES)))),
                _ if message == 0 => with_parent(None),
                _ => with_parent(Some(&format!("m{}", random.below(message)))),
            };
            let kind = if random.below(16) == 0 {
                "compaction"
            } else {
                "message"
            };
            add_record(&connection, kind, &id, &data);
            described.push(format!("{kind} {id} {data}"));
        }
        for session in 0..random.below(4) {
            let tip = (random.below(6) != 0).then(|| format!("m{}", random.below(MESSAGES)));
            add_session(&connection, session, tip.as_deref());
            described.push(format!("tip {tip:?}"));
        }
        for message in 0..MESSAGES {
            let id = format!("m{message}");
            let expected = reached_from_a_tip(&connection, &id);
            match expected {
                Ok(true) => referenced += 1,
                Ok(false) => unreferenced += 1,
                Err(_) => undecidable += 1,
            }
            assert_eq!(
                message_referenced(&connection, &id).unwrap(),
                expected.unwrap_or(true),
                "{id} in {described:#?}"
            );
        }
    }
    assert!(
        referenced > 200 && unreferenced > 200 && undecidable > 200,
        "{referenced} referenced, {unreferenced} unreferenced, {undecidable} undecidable"
    );
}

#[test]
fn a_message_only_a_lenient_json_parser_can_read_keeps_its_parent() {
    let connection = database();
    add_record(&connection, "message", "root", &with_parent(None));
    add_record(&connection, "message", "lenient", "{parent_id: 'root'}");
    add_record(&connection, "message", "tip", &with_parent(Some("lenient")));
    assert!(!message_referenced(&connection, "root").unwrap());

    add_session(&connection, 0, Some("tip"));
    assert!(reached_from_a_tip(&connection, "root").unwrap());
    assert!(message_referenced(&connection, "root").unwrap());
}
