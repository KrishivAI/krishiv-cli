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
            "CREATE PRIVATE LIVE VIEW a AS SELECT 1",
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
    assert_eq!(text(sql), sql);
    // It may be the old prefix or a column's.
    assert_eq!(with(Outcome::NotRecognised, sql), ["live.x"]);
}

#[test]
fn the_old_prefix_goes_only_where_a_table_is_named() {
    for (old, new) in [
        (
            "SELECT * FROM LIVE.a, live.b x JOIN LIVE.c ON x.i = c.i",
            "SELECT * FROM a, b x JOIN c ON x.i = c.i",
        ),
        (
            "SELECT LIVE.a.x FROM LIVE.a WHERE y IN (SELECT z FROM (LIVE.b))",
            "SELECT a.x FROM a WHERE y IN (SELECT z FROM (b))",
        ),
        ("SELECT * FROM STREAM LIVE.a", "SELECT * FROM STREAM a"),
        ("SELECT * FROM `LIVE`.a", "SELECT * FROM `LIVE`.a"),
        (
            "SELECT live.x, live.y FROM events live",
            "SELECT live.x, live.y FROM events live",
        ),
        (
            "WITH live AS (SELECT * FROM LIVE.a) SELECT live.x FROM live",
            "WITH live AS (SELECT * FROM a) SELECT live.x FROM live",
        ),
        (
            "SELECT extract(YEAR FROM live.ts) FROM LIVE.a AS live",
            "SELECT extract(YEAR FROM live.ts) FROM a AS live",
        ),
        (
            "SELECT * FROM LIVE.a live WHERE x IS DISTINCT FROM live.y",
            "SELECT * FROM a live WHERE x IS DISTINCT FROM live.y",
        ),
        (
            "SELECT 'LIVE.é;' AS é FROM LIVE.été;\r\nSELECT 1",
            "SELECT 'LIVE.é;' AS é FROM été;\r\nSELECT 1",
        ),
    ] {
        let (old, new) = [old, new]
            .map(|q| format!("CREATE MATERIALIZED VIEW m AS {q}"))
            .into();
        assert_eq!(text(&old), new);
        assert!(with(Outcome::NotRecognised, &old).is_empty(), "{old}");
    }
}

#[test]
fn a_private_table_is_not_made_visible() {
    let sql = "CREATE OR REFRESH PRIVATE MATERIALIZED VIEW a AS SELECT 1";
    assert_eq!(text(sql), "CREATE PRIVATE MATERIALIZED VIEW a AS SELECT 1");
    assert_eq!(with(Outcome::NotTranslated, sql), ["PRIVATE"]);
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
        "CREATE FLOW s_a AS AUTO CDC INTO s.a FROM STREAM(b) KEYS (id) APPLY AS DELETE WHEN op = 'd' SEQUENCE BY ts COLUMNS * EXCEPT (op) STORED AS SCD TYPE 1;"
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
    // Out of place, so Spark refuses it: it must not be dropped.
    let sql = "CREATE FLOW f AS AUTO CDC INTO a FROM b ONCE KEYS (id) SEQUENCE BY ts";
    assert_eq!(text(sql), sql);
    assert_eq!(
        text("CREATE STREAMING TABLE a FLOW AUTO CDC FROM b KEYS (id) SEQUENCE BY ts COLUMNS x, y"),
        "CREATE STREAMING TABLE a FLOW AUTO CDC FROM b KEYS (id) SEQUENCE BY ts COLUMNS (x, y)"
    );
}

#[test]
fn a_change_flow_is_read_clause_by_clause() {
    let sql = "APPLY CHANGES INTO `my s`.a FROM b KEYS (id) SEQUENCE BY ts COLUMNS source, keys, sequence STORED AS SCD TYPE 2 TRACK HISTORY ON x";
    assert_eq!(
        text(sql),
        "CREATE FLOW `my s_a` AS AUTO CDC INTO `my s`.a FROM b KEYS (id) SEQUENCE BY ts COLUMNS (source, keys, sequence) STORED AS SCD TYPE 2 TRACK HISTORY ON x"
    );
    assert_eq!(
        with(Outcome::NotTranslated, sql),
        ["STORED AS SCD TYPE 2", "TRACK HISTORY ON x"]
    );
    let sql = "CREATE FLOW f AS AUTO CDC INTO a FROM (SELECT * FROM b WHERE columns > 1) KEYS (id) SEQUENCE BY ts";
    assert_eq!(text(sql), sql);
}

#[test]
fn a_mask_is_told_from_a_column_of_that_name() {
    let sql = "CREATE STREAMING TABLE a (mask STRING, s STRUCT<mask: INT>)";
    assert_eq!(with(Outcome::NotTranslated, sql), Vec::<String>::new());
    let sql = "CREATE STREAMING TABLE a (x STRING MASK f)";
    assert_eq!(with(Outcome::NotTranslated, sql), ["x STRING MASK f"]);
}

#[test]
fn an_unknown_answer_to_a_violation_is_left() {
    let sql = "CREATE STREAMING TABLE a (CONSTRAINT c EXPECT (x > 0) ON VIOLATION QUARANTINE ROW)";
    assert_eq!(text(sql), sql);
    assert_eq!(with(Outcome::NotRecognised, sql).len(), 1);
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

#[test]
fn a_name_with_a_parameter_is_read_whole() {
    for name in [
        "${schema}.orders",
        "${env}_sales.orders",
        "sales_${env}.orders",
        "a.${my.table}",
    ] {
        let sql = format!(
            "CREATE OR REFRESH STREAMING TABLE {name} (id INT, CONSTRAINT c EXPECT (id > 0) ON VIOLATION DROP ROW) AS SELECT * FROM STREAM(s)"
        );
        assert_eq!(with(Outcome::NotTranslated, &sql).len(), 1, "{sql}");
    }
    let sql = "APPLY CHANGES INTO ${schema}.a FROM b KEYS (id) SEQUENCE BY ts;\nAPPLY CHANGES INTO ${schema}.${my.b} FROM b KEYS (id) SEQUENCE BY ts;";
    assert_eq!(
        text(sql),
        "CREATE FLOW `${schema}_a` AS AUTO CDC INTO ${schema}.a FROM b KEYS (id) SEQUENCE BY ts;\nCREATE FLOW `${schema}_${my.b}` AS AUTO CDC INTO ${schema}.${my.b} FROM b KEYS (id) SEQUENCE BY ts;"
    );
}

#[test]
fn a_name_live_counts_only_in_its_query() {
    for (old, new) in [
        (
            "SELECT LIVE.t.id FROM LIVE.t WHERE EXISTS (SELECT 1 FROM other AS live)",
            "SELECT t.id FROM t WHERE EXISTS (SELECT 1 FROM other AS live)",
        ),
        // The query around it gives the name to the inner one.
        (
            "SELECT 1 FROM other AS live WHERE EXISTS (SELECT live.id)",
            "SELECT 1 FROM other AS live WHERE EXISTS (SELECT live.id)",
        ),
    ] {
        assert_eq!(
            text(&format!("CREATE LIVE TABLE r AS {old};")),
            format!("CREATE MATERIALIZED VIEW r AS {new};")
        );
    }
}

#[test]
fn a_statement_that_is_not_supported_stays_as_it_is() {
    for sql in [
        "DELETE FROM LIVE.orders WHERE id = 1",
        "INSERT INTO LIVE.orders SELECT * FROM LIVE.b",
    ] {
        assert_eq!(text(sql), sql);
    }
}

#[test]
fn a_check_has_the_names_without_their_quotes() {
    let converted = convert_sql(
        "a.sql",
        "CREATE OR REFRESH STREAMING TABLE `a``b` (CONSTRAINT ```q``` EXPECT (id > 0)) AS SELECT * FROM STREAM(s)",
    );
    assert_eq!(
        converted.checks,
        [Check {
            dataset: "a`b".into(),
            name: "`q`".into(),
            expr: "id > 0".into(),
        }]
    );
}

#[test]
fn flows_of_different_targets_have_different_names() {
    let flow =
        |target: &str| format!("APPLY CHANGES INTO {target} FROM b KEYS (id) SEQUENCE BY c;");
    let new = text(&format!(
        "{}\n{}",
        flow("sales.orders"),
        flow("sales_orders")
    ));
    let names: Vec<_> = new
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        .collect();
    assert_eq!(names.len(), 2, "{new}");
    assert_ne!(names[0], names[1], "{new}");
}

#[test]
fn a_word_of_a_clause_may_be_a_name() {
    for (from, by) in [
        ("${columns}.events", "ts"),
        ("a.columns", "ts"),
        ("b", "columns"),
    ] {
        let rest = format!("FROM {from} KEYS (id) SEQUENCE BY {by}");
        let new = text(&format!("APPLY CHANGES INTO a {rest};"));
        assert!(
            new.ends_with(&format!(" AS AUTO CDC INTO a {rest};")),
            "{new}"
        );
    }
}
