// SPDX-License-Identifier: Apache-2.0
//! Pipeline SQL: what is written, and what the report says of it.

use krishiv_convert::{Check, Outcome, convert_sql};

/// Converts one statement: the new text, and the outcomes after the first with their constructs.
fn convert(sql: &str) -> (String, Vec<(Outcome, String)>) {
    let converted = convert_sql("a.sql", sql);
    let entries = converted
        .entries
        .into_iter()
        .map(|e| (e.outcome, e.construct))
        .collect();
    (converted.text, entries)
}

fn text(sql: &str) -> String {
    convert(sql).0
}

/// The constructs with this outcome.
fn with(outcome: Outcome, sql: &str) -> Vec<String> {
    convert(sql)
        .1
        .into_iter()
        .filter(|(o, _)| *o == outcome)
        .map(|(_, construct)| construct)
        .collect()
}

#[test]
fn datasets_take_the_words_of_open_spark() {
    for (old, new) in [
        (
            "CREATE OR REFRESH STREAMING TABLE a AS SELECT * FROM STREAM(LIVE.b);",
            "CREATE STREAMING TABLE a AS SELECT * FROM STREAM(b);",
        ),
        (
            "create or refresh streaming live table a as select 1",
            "create STREAMING TABLE a as select 1",
        ),
        (
            "CREATE LIVE TABLE a AS SELECT 1",
            "CREATE MATERIALIZED VIEW a AS SELECT 1",
        ),
        (
            "CREATE LIVE VIEW a AS SELECT 1",
            "CREATE TEMPORARY VIEW a AS SELECT 1",
        ),
        (
            "CREATE TEMPORARY LIVE VIEW a AS SELECT 1",
            "CREATE TEMPORARY VIEW a AS SELECT 1",
        ),
        (
            "CREATE TEMPORARY VIEW a AS SELECT 1",
            "CREATE TEMPORARY VIEW a AS SELECT 1",
        ),
        (
            "CREATE STREAMING TABLE a FLOW INSERT BY NAME SELECT 1",
            "CREATE STREAMING TABLE a AS SELECT 1",
        ),
    ] {
        let (text, entries) = convert(old);
        assert_eq!(text, new);
        assert!(
            entries.iter().all(|(o, _)| *o == Outcome::Translated),
            "{old}"
        );
    }
}

#[test]
fn text_and_comments_stay_as_they_are() {
    let sql = "-- LIVE.a; CREATE LIVE TABLE\nCREATE MATERIALIZED VIEW a\n  COMMENT 'from LIVE.b; x'\nAS SELECT live.x, t.live.y FROM b;\n";
    // `live.x` is taken for the old prefix: the two cannot be told apart, and `LIVE` was reserved for it.
    assert_eq!(text(sql), sql.replace("SELECT live.x", "SELECT x"));
}

#[test]
fn a_private_table_becomes_visible_and_the_report_says_so() {
    let sql = "CREATE OR REFRESH PRIVATE MATERIALIZED VIEW a AS SELECT 1";
    assert_eq!(text(sql), "CREATE MATERIALIZED VIEW a AS SELECT 1");
    assert_eq!(with(Outcome::Different, sql), ["PRIVATE"]);
}

#[test]
fn an_expectation_that_warns_moves_to_a_check() {
    let converted = convert_sql(
        "a.sql",
        "CREATE STREAMING TABLE s.a (id INT, CONSTRAINT `id set` EXPECT (id IS NOT NULL AND f(id))) AS SELECT 1",
    );
    assert_eq!(
        converted.text,
        "CREATE STREAMING TABLE s.a (id INT) AS SELECT 1"
    );
    assert_eq!(
        converted.checks,
        [Check {
            dataset: "s.a".into(),
            name: "id set".into(),
            expr: "id IS NOT NULL AND f(id)".into(),
        }]
    );
    assert_eq!(
        text("CREATE LIVE TABLE a (CONSTRAINT x EXPECT (b > 0)) AS SELECT 1"),
        "CREATE MATERIALIZED VIEW a AS SELECT 1"
    );
}

#[test]
fn an_expectation_that_drops_or_fails_is_never_weakened() {
    for action in ["DROP ROW", "FAIL UPDATE"] {
        let sql = format!(
            "CREATE STREAMING TABLE a (CONSTRAINT x EXPECT (b > 0) ON VIOLATION {action}) AS SELECT 1"
        );
        let converted = convert_sql("a.sql", &sql);
        assert_eq!(converted.text, sql);
        assert!(converted.checks.is_empty());
        assert_eq!(with(Outcome::NotTranslated, &sql).len(), 1);
    }
    let view = "CREATE TEMPORARY VIEW a (CONSTRAINT x EXPECT (b > 0)) AS SELECT 1";
    assert_eq!(text(view), view);
    assert_eq!(with(Outcome::NotTranslated, view).len(), 1);
}

#[test]
fn what_guards_access_stays_so_the_file_is_refused() {
    for (sql, construct) in [
        (
            "CREATE STREAMING TABLE a WITH ROW FILTER f ON (b) AS SELECT 1",
            "WITH ROW FILTER f ON (b)",
        ),
        (
            "CREATE MATERIALIZED VIEW a (b STRING MASK f) AS SELECT 1",
            "b STRING MASK f",
        ),
    ] {
        assert_eq!(text(sql), sql);
        assert_eq!(with(Outcome::NotTranslated, sql), [construct]);
    }
}

#[test]
fn clauses_that_change_no_rows_are_removed() {
    let sql = "CREATE STREAMING TABLE a CLUSTER BY AUTO LOCATION 's3://b/c' COMMENT 'd' TBLPROPERTIES ('quality' = 'gold', 'delta.enableChangeDataFeed' = 'true') AS SELECT 1";
    assert_eq!(
        text(sql),
        "CREATE STREAMING TABLE a COMMENT 'd' TBLPROPERTIES ('quality' = 'gold') AS SELECT 1"
    );
    assert_eq!(with(Outcome::Different, sql).len(), 3);
    assert_eq!(
        text("CREATE MATERIALIZED VIEW a REFRESH POLICY INCREMENTAL STRICT AS SELECT 1"),
        "CREATE MATERIALIZED VIEW a AS SELECT 1"
    );
}

#[test]
fn columns_need_types_in_a_table_and_not_in_a_view() {
    let list = |kind: &str| format!("CREATE {kind} a (b, c COMMENT 'd') AS SELECT 1, 2");
    assert_eq!(
        with(Outcome::NotTranslated, &list("MATERIALIZED VIEW")).len(),
        2
    );
    assert!(with(Outcome::NotTranslated, &list("TEMPORARY VIEW")).is_empty());
}

#[test]
fn apply_changes_becomes_a_flow_named_after_its_target() {
    let sql = "APPLY CHANGES INTO LIVE.s.a FROM STREAM(LIVE.b) KEYS (id) APPLY AS DELETE WHEN op = 'd' SEQUENCE BY ts COLUMNS * EXCEPT (op) STORED AS SCD TYPE 1;";
    let (text, entries) = convert(sql);
    assert_eq!(
        text,
        "CREATE FLOW a AS AUTO CDC INTO s.a FROM STREAM(b) KEYS (id) APPLY AS DELETE WHEN op = 'd' SEQUENCE BY ts COLUMNS * EXCEPT (op) STORED AS SCD TYPE 1;"
    );
    assert_eq!(entries.len(), 1);
}

#[test]
fn change_flow_clauses_without_an_equal_stay() {
    let sql = "CREATE FLOW f AS AUTO CDC INTO a FROM b KEYS (id) IGNORE NULL UPDATES APPLY AS TRUNCATE WHEN op = 't' SEQUENCE BY ts STORED AS SCD TYPE 2";
    assert_eq!(text(sql), sql);
    assert_eq!(
        with(Outcome::NotTranslated, sql),
        [
            "IGNORE NULL UPDATES",
            "APPLY AS TRUNCATE WHEN op = 't'",
            "STORED AS SCD TYPE 2"
        ]
    );
    assert_eq!(
        text("CREATE STREAMING TABLE a FLOW AUTO CDC FROM b KEYS (id) SEQUENCE BY ts COLUMNS x, y"),
        "CREATE STREAMING TABLE a FLOW AUTO CDC FROM b KEYS (id) SEQUENCE BY ts COLUMNS (x, y)"
    );
}

#[test]
fn flows_that_run_once_or_replace_stay() {
    for sql in [
        "CREATE FLOW f AS INSERT ONCE INTO a BY NAME SELECT 1",
        "CREATE STREAMING TABLE a FLOW REPLACE WHERE b > 1 BY NAME SELECT 1",
        "CREATE FLOW f DEPENDS ON (g) AS INSERT INTO a BY NAME SELECT 1",
    ] {
        assert_eq!(text(sql), sql);
        assert_eq!(with(Outcome::NotTranslated, sql).len(), 1, "{sql}");
    }
}

#[test]
fn other_statements_and_auto_loader_are_reported() {
    assert_eq!(
        with(
            Outcome::NotTranslated,
            "SET a = b; USE SCHEMA c; OPTIMIZE d"
        ),
        ["OPTIMIZE d"]
    );
    assert_eq!(
        with(
            Outcome::NotTranslated,
            "CREATE STREAMING TABLE a AS SELECT * FROM STREAM read_files('/x', format => 'json')"
        ),
        ["read_files('/x', format => 'json')"]
    );
}

#[test]
fn a_file_that_cannot_be_read_is_left_alone() {
    let sql = "CREATE LIVE TABLE a AS SELECT 1;\nSELECT 'x";
    let converted = convert_sql("a.sql", sql);
    assert_eq!(converted.text, sql);
    assert_eq!(converted.entries.len(), 1);
    assert_eq!(converted.entries[0].line, 2);
    assert_eq!(converted.entries[0].outcome, Outcome::NotRecognised);
}

#[test]
fn a_converted_file_converts_to_itself() {
    let once = text(
        "CREATE OR REFRESH STREAMING LIVE TABLE a AS SELECT * FROM STREAM(LIVE.b); APPLY CHANGES INTO a FROM b KEYS (id) SEQUENCE BY c COLUMNS d, e;",
    );
    assert_eq!(text(&once), once);
}
