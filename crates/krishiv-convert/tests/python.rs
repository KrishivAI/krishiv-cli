// SPDX-License-Identifier: Apache-2.0
//! Pipeline Python: what is written, and what the report says of it.

use krishiv_convert::{Check, Outcome, convert_python};

fn text(python: &str) -> String {
    convert_python("a.py", python).text
}

fn with(outcome: Outcome, python: &str) -> Vec<String> {
    convert_python("a.py", python)
        .entries
        .into_iter()
        .filter(|e| e.outcome == outcome)
        .map(|e| e.construct)
        .collect()
}

fn check(dataset: &str, name: &str, expr: &str) -> Check {
    Check {
        dataset: dataset.into(),
        name: name.into(),
        expr: expr.into(),
    }
}

#[test]
fn a_table_follows_what_its_function_reads() {
    let old = r#"import dlt

def source():
    return spark.readStream.table("raw.events")

@dlt.table(name="events", comment="c")
def f():
    return source()

@dlt.table
def daily():
    return dlt.read("events").groupBy("day").count()

@dlt.view()
def recent():
    return spark.sql("SELECT * FROM LIVE.daily")

@dlt.table
def by_sql():
    return spark.sql("SELECT * FROM STREAM(LIVE.events)")
"#;
    let new = r#"from pyspark import pipelines as dp

def source():
    return spark.readStream.table("raw.events")

@dp.table(name="events", comment="c")
def f():
    return source()

@dp.materialized_view
def daily():
    return spark.read.table("events").groupBy("day").count()

@dp.temporary_view()
def recent():
    return spark.sql("SELECT * FROM daily")

@dp.table
def by_sql():
    return spark.sql("SELECT * FROM STREAM(events)")
"#;
    assert_eq!(text(old), new);
    assert!(
        convert_python("a.py", old)
            .entries
            .iter()
            .all(|e| e.outcome == Outcome::Translated)
    );
    assert_eq!(text(new), new);
}

#[test]
fn a_table_that_reads_nothing_known_is_reported() {
    for (import, table) in [
        ("import dlt", "dlt.table"),
        ("import dlt as dp", "dp.table"),
        ("from dlt import table", "table"),
    ] {
        let python = format!("{import}\n@{table}\ndef a():\n    return helper.load()\n");
        assert!(text(&python).contains("\n@dlt.table\n"), "{python}");
        assert!(!text(&python).contains("import dlt"), "{python}");
        assert_eq!(with(Outcome::NotRecognised, &python), [table]);
    }
}

#[test]
fn a_table_made_by_a_call_is_not_guessed() {
    let python = "import dlt\ndlt.table(name='a')(load)\n";
    assert_eq!(
        text(python),
        "from pyspark import pipelines as dp\ndlt.table(name='a')(load)\n"
    );
    assert_eq!(
        with(Outcome::NotRecognised, python),
        ["dlt.table(name='a')"]
    );
}

#[test]
fn a_function_defined_twice_is_not_guessed() {
    let python = "import dlt\nif x:\n    def s():\n        return spark.read.table('a')\nelse:\n    def s():\n        return spark.readStream.table('a')\n@dlt.table\ndef a():\n    return s()\n";
    assert_eq!(with(Outcome::NotRecognised, python), ["dlt.table"]);
}

#[test]
fn a_name_given_by_place_is_the_datasets() {
    let python = "import dlt\n@dlt.expect('c', 'x > 0')\n@dlt.table('orders')\ndef f():\n    return spark.read.table('s')\n";
    assert_eq!(
        text(python),
        "from pyspark import pipelines as dp\n@dp.materialized_view(name='orders')\ndef f():\n    return spark.read.table('s')\n"
    );
    assert_eq!(
        convert_python("a.py", python).checks,
        [check("orders", "c", "x > 0")]
    );
}

#[test]
fn a_private_table_is_not_made_visible() {
    let python = "import dlt\n@dlt.table(private=True, temporary=False)\ndef a():\n    return spark.read.table('s')\n";
    assert!(text(python).contains("(private=True)"));
    assert_eq!(with(Outcome::NotTranslated, python), ["private=True"]);
}

#[test]
fn the_old_prefix_goes_only_where_a_table_is_named() {
    let python = "import dlt\na = spark.table('live.x')\nb = spark.sql('SELECT live.y FROM LIVE.t live')\nc = spark.sql(\"SELECT 'open FROM LIVE.t\")\nd = spark.sql('SELECT live.y FROM z')\n";
    assert_eq!(
        text(python),
        python
            .replace("import dlt", "from pyspark import pipelines as dp")
            .replace("'live.x'", "'x'")
            .replace("LIVE.t live", "t live")
    );
    assert_eq!(with(Outcome::NotRecognised, python).len(), 2);
}

#[test]
fn lines_may_end_as_on_windows() {
    let python = "import dlt\r\n@dlt.expect('é', 'x > 0')\r\n@dlt.view\r\ndef a():\r\n    return spark.read.table('é')\r\n@dlt.expect('é', 'x > 0')\r\n@dlt.table\r\ndef b():\r\n    return dlt.read('a')\r\n";
    let new = text(python);
    assert!(
        new.contains("\r\n@dp.materialized_view\r\ndef b()"),
        "{new}"
    );
    assert_eq!(new.matches('\n').count(), new.matches("\r\n").count());
}

#[test]
fn every_way_to_import_the_module_works() {
    let body = "\n@M.table\ndef a():\n    return spark.readStream.table('b')\n";
    for (old, old_name, new, new_name) in [
        (
            "import dlt as x",
            "x",
            "from pyspark import pipelines as x",
            "x",
        ),
        ("import dlt; dp = 1", "dlt", "import dlt; dp = 1", "dlt"),
        (
            "dp = 1\nimport dlt",
            "dlt",
            "dp = 1\nfrom pyspark import pipelines as dlt",
            "dlt",
        ),
        (
            "from pyspark import pipelines as p",
            "p",
            "from pyspark import pipelines as p",
            "p",
        ),
    ] {
        let source = format!("{old}{}", body.replace('M', old_name));
        assert_eq!(
            text(&source),
            format!("{new}{}", body.replace('M', new_name))
        );
    }
    assert_eq!(
        text(
            "from dlt import (\n    table,\n    read_stream as rs,\n)\n@table\ndef a():\n    return rs('b')\n"
        ),
        "from pyspark import pipelines as dp\n@dp.table\ndef a():\n    return spark.readStream.table('b')\n"
    );
    // A batch read under another name is no stream, and the report is sure of it.
    let batch = "from dlt import table, read as r\n@table\ndef a():\n    return r('b')\n";
    assert_eq!(
        text(batch),
        "from pyspark import pipelines as dp\n@dp.materialized_view\ndef a():\n    return spark.read.table('b')\n"
    );
    assert!(with(Outcome::Different, batch).is_empty());
    for refused in ["from dlt import *\n", "import os, dlt\n"] {
        assert_eq!(text(refused), refused);
        assert_eq!(with(Outcome::NotTranslated, refused).len(), 1);
    }
}

#[test]
fn expectations_that_warn_become_checks() {
    let python = r#"import dlt
RULES = {
    "a set": "a IS NOT NULL",
    "b": "b > " "0",
}

@dlt.table(name="t")
@dlt.expect("c", "c < 1")  # why
@dlt.expect_all(RULES)
@dlt.expect_all({"d": "d = 'x'"})
def f():
    return spark.readStream.table("s")
"#;
    let converted = convert_python("a.py", python);
    assert_eq!(
        converted.checks,
        [
            check("t", "c", "c < 1"),
            check("t", "a set", "a IS NOT NULL"),
            check("t", "b", "b > 0"),
            check("t", "d", "d = 'x'"),
        ]
    );
    assert!(
        converted
            .text
            .contains("@dp.table(name=\"t\")\n# why\ndef f():")
    );
}

#[test]
fn an_expectation_is_kept_when_it_drops_fails_or_is_computed() {
    for (decorator, extra) in [
        ("expect_or_drop('a', 'a > 0')", ""),
        ("expect_or_fail('a', 'a > 0')", ""),
        ("expect_all_or_drop({'a': 'a > 0'})", ""),
        ("expect('a', f'a > {n}')", ""),
        ("expect_all(rules())", ""),
        ("expect_all(R)", "R = {'a': 'b'}\nR['c'] = 'd'\n"),
        ("expect_all(R)", "R = {'a': 'b'}\nR.update(x)\n"),
        ("expect_all(R)", "R = {'a': 'b'} | x\n"),
    ] {
        let python = format!(
            "import dlt\n{extra}@dlt.table\n@dlt.{decorator}\ndef t():\n    return spark.read.table('s')\n"
        );
        let converted = convert_python("a.py", &python);
        assert!(converted.checks.is_empty(), "{decorator}");
        assert!(
            converted.text.contains(&format!("@dp.{decorator}")),
            "{decorator}"
        );
        assert_eq!(
            with(Outcome::NotTranslated, &python).len(),
            1,
            "{decorator}"
        );
    }
}

#[test]
fn a_check_needs_a_dataset_whose_name_is_written_out() {
    let python = "import dlt\nfor n in names:\n    @dlt.table(name=f'{n}_x')\n    @dlt.expect('a', 'a > 0')\n    def t():\n        return spark.read.table(n)\n";
    let converted = convert_python("a.py", python);
    assert!(converted.checks.is_empty());
    assert!(converted.text.contains("    @dp.expect('a', 'a > 0')\n"));
}

#[test]
fn arguments_without_an_equal_go_or_stay_by_what_they_guard() {
    let python = "import dlt\n@dlt.table(\n    name='a',\n    path='/x',\n    temporary=True,\n    row_filter='f ON (b)',\n    table_properties={'quality': 'gold', 'delta.appendOnly': 'true'},\n    cluster_by_auto=False,\n)\ndef t():\n    return spark.readStream.table('s')\n";
    assert_eq!(
        text(python),
        "from pyspark import pipelines as dp\n@dp.table(\n    name='a',\n    temporary=True,\n    row_filter='f ON (b)',\n    table_properties={'quality': 'gold'},\n)\ndef t():\n    return spark.readStream.table('s')\n"
    );
    assert_eq!(
        with(Outcome::NotTranslated, python),
        ["temporary=True", "row_filter='f ON (b)'"]
    );
    assert_eq!(with(Outcome::Different, python).len(), 2);
}

#[test]
fn change_flows_name_their_arguments_because_the_order_differs() {
    let python = "import dlt\ndlt.create_target_table('t')\ndlt.apply_changes('LIVE.t', 's', ['id'], 'ts', None, False, stored_as_scd_type='1', apply_as_deletes=expr('d'))\n";
    assert_eq!(
        text(python),
        "from pyspark import pipelines as dp\ndp.create_streaming_table('t')\ndp.create_auto_cdc_flow(target='t', source='s', keys=['id'], sequence_by='ts', stored_as_scd_type='1', apply_as_deletes=expr('d'))\n"
    );
    let refused = "import dlt\ndlt.apply_changes(target='t', source='s', keys=['id'], sequence_by='ts', ignore_null_updates=True, stored_as_scd_type=2)\n";
    assert_eq!(
        with(Outcome::NotTranslated, refused),
        ["ignore_null_updates=True", "stored_as_scd_type=2"]
    );
    assert!(text(refused).contains("ignore_null_updates=True, stored_as_scd_type=2)"));
}

#[test]
fn append_flows_and_streaming_tables() {
    let python = "import dlt\ndlt.create_streaming_table('t', expect_all={'a': 'a > 0'})\n@dlt.append_flow('t', comment='c')\ndef f():\n    return spark.readStream.table('x.y.z')\n";
    let converted = convert_python("a.py", python);
    assert_eq!(
        converted.text,
        "from pyspark import pipelines as dp\ndp.create_streaming_table('t')\n@dp.append_flow(target='t')\ndef f():\n    return spark.readStream.table('x.y.z')\n"
    );
    assert_eq!(converted.checks, [check("t", "a", "a > 0")]);
    // The check, the comment, and the table of another catalog.
    assert_eq!(with(Outcome::Different, python).len(), 3);
}

#[test]
fn what_exists_only_on_the_other_platform_is_reported() {
    let python = "# Databricks notebook source\n# MAGIC %pip install x\n# MAGIC -U\nimport dlt\nkey = dbutils.secrets.get('a', 'b')\n@dlt.table\ndef t():\n    return spark.readStream.format('cloudFiles').load('/x')\ndlt.apply_changes_from_snapshot(target='t')\ndlt.something_new()\nx = dlt.table\n";
    assert_eq!(
        with(Outcome::NotTranslated, python),
        [
            "# MAGIC %pip install x",
            "dbutils.secrets.get",
            "format('cloudFiles')",
            "dlt.apply_changes_from_snapshot(target='t')",
        ]
    );
    assert_eq!(
        with(Outcome::NotRecognised, python),
        ["dlt.something_new()", "dlt.table"]
    );
}

#[test]
fn a_file_that_cannot_be_read_is_left_alone() {
    let python = "import dlt\nx = (1\n";
    let converted = convert_python("a.py", python);
    assert_eq!(converted.text, python);
    assert_eq!(converted.entries[0].line, 2);
}

#[test]
fn a_file_without_a_pipeline_is_not_touched() {
    let python = "import os\n\n@cache\ndef a():\n    return os.name\n";
    let converted = convert_python("a.py", python);
    assert_eq!(converted.text, python);
    assert!(converted.entries.is_empty());
}

/// A table function that reads a batch and uses `expression`, after `before`.
fn joined(before: &str, expression: &str) -> String {
    format!(
        "import dlt\n{before}\n@dlt.table\ndef a():\n    return spark.read.table('r').join({expression}, 'id')\n"
    )
}

#[test]
fn a_name_the_file_does_not_explain_is_not_taken_for_a_batch() {
    for (before, expression) in [
        ("from helpers import load", "load()"),
        ("from helpers import events", "events"),
        ("import helpers", "helpers.load()"),
        ("import helpers.io as h", "h.load()"),
        ("from .helpers import (load, other as o)", "o()"),
        ("from helpers import *", "load()"),
        (
            "from pyspark.sql.functions import *\nfrom helpers import *",
            "load()",
        ),
        ("# MAGIC %run ./helpers", "load()"),
        ("", "load()"),
        ("from helpers import load\nevents = load()", "events"),
        ("a, b = load()", "b"),
        ("frames = {}\nframes['e'] = load()", "frames['e']"),
        (
            "info = 'k'\nd = {}\nd[info] = spark.readStream.table('e')\ndef load():\n    return d",
            "load()",
        ),
        (
            "if x:\n    e = spark.read.table('a')\nelse:\n    e = spark.readStream.table('a')",
            "e",
        ),
        ("from helpers import load", "load(mode='x')"),
        (
            "from helpers import load",
            "load(1, 2) if x == 1 else load(flag=True)",
        ),
        (
            "e = None\ndef start():\n    global e\n    e = spark.readStream.table('e')",
            "e",
        ),
        ("e = None\nif x: e = load()", "e"),
        ("e = None\nf = e = load()", "e"),
        ("e = None\nn = 1; e = load()", "e"),
        ("e = None\nimport json; e = load()", "e"),
        ("e = None\nwith load() as e: pass", "e"),
        ("e = None\nprint(e := load())", "e"),
        ("e = spark.readStream.table('e')", "[e for e in [1]][0]"),
        ("from helpers import e", "(lambda a=e: a)()"),
        (
            "from helpers import load as format\nformat = load()",
            "format",
        ),
        ("from helpers import filter", "filter()"),
        ("if x: format = load()", "format"),
        (
            "from pyspark.sql.functions import *\nclass Cfg:\n    src = spark.readStream.table('e')",
            "Cfg.src",
        ),
        (
            "from pyspark.sql.functions import *\nclass Reader:\n    def __init__(self):\n        self.df = spark.readStream.table('e')\nr = Reader()",
            "r.df",
        ),
        (
            "from pyspark.sql.functions import *\nx.y, e = 1, spark.readStream.table('e')",
            "e",
        ),
        ("from pyspark.sql.functions import *\n[e] = load()", "e"),
        (
            "from pyspark.sql.functions import *\nasync def load():\n    return spark.readStream.table('e')",
            "load()",
        ),
        (
            "try:\n    from helpers import load\nexcept ImportError:\n    def load():\n        return spark.read.table('a')",
            "load()",
        ),
        (
            "def load():\n    return spark.read.table('a')\nload = other.load",
            "load()",
        ),
        (
            "from helpers import wrap\n@wrap\ndef load():\n    return spark.read.table('a')",
            "load()",
        ),
        (
            "e = []\n[e.append(s) for s in [spark.readStream.table('e')]]",
            "e[0]",
        ),
        ("", "spark.sql('SELECT * FROM stream')"),
        // It may also be the start of a longer name, a table called as a clause, or no SQL at all.
        ("", "spark.sql(f'SELECT * FROM stream{n}')"),
        ("", "spark.sql('SELECT * FROM stream%s' % n)"),
        ("", "spark.sql('SELECT * FROM STREAM window')"),
        ("", "spark.sql('SELECT * FROM (SELECT * FROM STREAM sort)')"),
        ("", "spark.sql('SELECT * FROM stream VERSION AS OF 3')"),
        ("", "spark.sql(\"SELECT 'a FROM STREAM b\")"),
        // `case` sets a variable of the file.
        (
            "e = spark.readStream.table('e')\nmatch x:\n    case e: pass",
            "e",
        ),
        (
            "e = spark.readStream.table('e')\nmatch x:\n    case A(b=[e, _]): pass",
            "e",
        ),
        (
            "e = spark.readStream.table('e')\nmatch x:\n    case 1: e = y",
            "e",
        ),
        // So may these.
        (
            "e = spark.read.table('e')\nglobals()['e'] = spark.readStream.table('e')",
            "e",
        ),
        ("e = spark.read.table('e')\nexec(code)", "e"),
        ("", "spark.table('a').comment('Rows from stream sources')"),
        (
            "@add_method(DataFrame)\ndef load(df):\n    return spark.readStream.table('e')",
            "spark.table('x').load()",
        ),
        (
            "class Source:\n    def load(self):\n        return spark.readStream.table('e')",
            "spark.table('x').join(source_of(1).load())",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nDataFrame.load, DataFrame.save = f, f",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nDataFrame.load: Callable = f",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nvars(DataFrame).update(load=f)",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nsetattr(DataFrame, 'load', f)",
            "spark.table('x').load()",
        ),
        (
            "def load(df):\n    return spark.readStream.table('e')\nDataFrame.load = load",
            "spark.table('x').load()",
        ),
        (
            "def load(df):\n    return spark.readStream.table('e')\nsetattr(DataFrame, 'load', load)",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nfor n in ['load']:\n    setattr(DataFrame, n, f)",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nsetattr(DataFrame, f'lo{1}', f)",
            "spark.table('x').load()",
        ),
        (
            "def f(df):\n    return spark.readStream.table('e')\nput = setattr\nput(DataFrame, 'load', f)",
            "spark.table('x').load()",
        ),
    ] {
        let python = joined(before, expression);
        assert!(text(&python).contains("\n@dlt.table\n"), "{python}");
        assert_eq!(
            with(Outcome::NotRecognised, &python),
            ["dlt.table"],
            "{python}"
        );
    }
    // The name stands in a statement of its own, where `=` and `==` do not make it a variable.
    for body in [
        "return load(mode='x')",
        "return load == other",
        "if load == None:\n        return 1",
        "global e\n    e = e.where('a')\n    return e",
    ] {
        let python = format!(
            "import dlt\nfrom helpers import load, other\ne = spark.readStream.table('e')\n@dlt.table\ndef a():\n    {body}\n"
        );
        assert_eq!(
            with(Outcome::NotRecognised, &python),
            ["dlt.table"],
            "{python}"
        );
    }
    // A function's parameters and variables hide the functions of the file, also from a function within it, and
    // `a.b = ...` makes no variable of `a`.
    let batch = "def e():\n    return spark.read.table('a')\n";
    let stream = "def e():\n    return spark.readStream.table('a')\n";
    let within = |head: &str, first: &str, value: &str| {
        format!(
            "def make({head}):\n    {first}\n    @dlt.table\n    def a():\n        return spark.read.table('r').join({value})\n"
        )
    };
    for (before, after) in [
        (batch, within("e", "pass", "e()")),
        (batch, within("x", "e = x", "e()")),
        (batch, within("x", "[e] = x", "e()")),
        (batch, within("x", "with x as (b, e): pass", "e()")),
        (
            stream,
            "@dlt.table\ndef a():\n    return spark.read.table('r').join([e for e in [1]], e())\n"
                .to_owned(),
        ),
        (
            "from helpers import e\n",
            "@dlt.table\ndef a():\n    e.b = 1\n    return e\n".to_owned(),
        ),
        (
            "from helpers import e\n",
            "@dlt.table\ndef a():\n    f = lambda c=1, e=2: 1\n    return e\n".to_owned(),
        ),
    ] {
        let python = format!("import dlt\n{before}{after}");
        assert_eq!(
            with(Outcome::NotRecognised, &python),
            ["dlt.table"],
            "{python}"
        );
    }
    // A chain of names that is too long to follow.
    let mut chain = "e0 = spark.read.table('a')".to_owned();
    for i in 1..5000 {
        chain.push_str(&format!("\ne{i} = e{}", i - 1));
    }
    let python = joined(&chain, "e4999");
    assert_eq!(with(Outcome::NotRecognised, &python), ["dlt.table"]);
    let factory = "import dlt\ndef make(events):\n    @dlt.table\n    def a():\n        return spark.read.table('r').join(events)\n";
    assert_eq!(with(Outcome::NotRecognised, factory), ["dlt.table"]);
}

#[test]
fn a_name_the_file_explains_is_followed() {
    for (before, expression, table) in [
        ("e = spark.readStream.table('e')", "e", "table"),
        ("e = spark.read.table('e')", "e", "materialized_view"),
        ("Q = 'SELECT * FROM r, STREAM(e)'", "spark.sql(Q)", "table"),
        (
            "from pyspark.sql import functions as F\nfrom config import NAME, SCHEMA",
            "spark.read.schema(SCHEMA).table(NAME).select(F.col('id'))",
            "materialized_view",
        ),
        (
            "from pyspark.sql.functions import *",
            "broadcast(spark.table('x'))",
            "materialized_view",
        ),
        (
            "KEEP = ['a']\ndef keep(df, columns=KEEP):\n    out = df.select(*[c for c in columns])\n    return out",
            "keep(spark.read.table('x'))",
            "materialized_view",
        ),
        (
            "for t in ['a', 'b']:\n    print(t)",
            "spark.table('x').hint(t)",
            "materialized_view",
        ),
        (
            "spark = SparkSession.builder.getOrCreate()\nspark.conf.set('a', 'b')\nfrom pyspark.sql import SparkSession",
            "spark.table('x')",
            "materialized_view",
        ),
        (
            "total: int = 1\ntotal += 1\ndef last(df, n: int = 2) -> int:\n    n *= 2\n    return df.limit(n)",
            "last(spark.table('x'), total)",
            "materialized_view",
        ),
        (
            "df = spark.table('y')\ndef same(df):\n    return df",
            "same(spark.table('x'))",
            "materialized_view",
        ),
        ("format = spark.readStream.table('e')", "format", "table"),
        (
            "from pyspark.sql import functions as F\nimport pyspark.sql.types as T",
            "spark.table('x').orderBy(F.col('id')).to(T.StructType())",
            "materialized_view",
        ),
        (
            "import logging\nlog = logging.getLogger('a')\ndef load():\n    log.info('load')\n    return spark.table('x')",
            "load()",
            "materialized_view",
        ),
        (
            "from functools import lru_cache\nfrom pyspark.sql.functions import *\n@lru_cache(maxsize=1)\ndef load():\n    return spark.read.table('a').where(col('b') > lit(1))",
            "load()",
            "materialized_view",
        ),
        (
            "def select():\n    return spark.readStream.table('e')",
            "spark.table('x').select('id')",
            "materialized_view",
        ),
        (
            "def load(e):\n    return spark.read.table('a')\ndef other(load):\n    return load",
            "load(1)",
            "materialized_view",
        ),
        (
            "",
            "spark.sql('SELECT * FROM regions, stream.events')",
            "materialized_view",
        ),
        (
            "",
            "spark.sql('SELECT * FROM stream WHERE id > 1')",
            "materialized_view",
        ),
        (
            "",
            "spark.sql('SELECT * FROM (SELECT * FROM stream) JOIN stream USING (id)')",
            "materialized_view",
        ),
        (
            "class Source:\n    def load(self):\n        return spark.read.table('e')",
            "spark.table('x').load()",
            "materialized_view",
        ),
        // The attribute that is set has another name.
        (
            "setattr(Config, 'mode', 'x')",
            "spark.table('x').limit(1)",
            "materialized_view",
        ),
        // The bare word is no SQL when it is not joined to more.
        (
            "from pyspark.sql import functions as F",
            "spark.table('x').withColumn('kind', F.lit('stream')).fillna('stream')",
            "materialized_view",
        ),
        (
            "",
            "spark.sql('SELECT * FROM stream FOR SYSTEM_VERSION AS OF 3')",
            "materialized_view",
        ),
        ("", "spark.sql('SELECT * FROM STREAM events')", "table"),
        (
            "",
            "spark.sql(\"SELECT * FROM STREAM events -- /* don't\")",
            "table",
        ),
        ("", "spark.sql('SELECT * FROM STREAM left.events')", "table"),
        ("", "spark.sql('SELECT * FROM STREAM `where`')", "table"),
        ("", "spark.sql(f'SELECT * FROM STREAM {name}')", "table"),
        ("", "spark.sql('SELECT * FROM STREAM ' + name)", "table"),
        // Texts that Python joins.
        ("", "spark.sql('SELECT * FROM ' 'STREAM(events)')", "table"),
        ("", "spark.sql('SELECT * FROM ' 'STREAM events')", "table"),
        (
            "",
            "spark.sql('SELECT * FROM ' + 'STREAM ' + name)",
            "table",
        ),
        (
            "",
            "spark.sql('SELECT * FROM ' + 'STREAM' + '(events)')",
            "table",
        ),
        (
            "",
            "spark.sql('SELECT * FROM ' 'STREAM' '(events)')",
            "table",
        ),
        (
            "",
            "spark.sql('SELECT * FROM a' + ', STREAM(' + name + ')')",
            "table",
        ),
    ] {
        let python = joined(before, expression);
        assert!(
            text(&python).contains(&format!("\n@dp.{table}\n")),
            "{}",
            text(&python)
        );
    }
    // The default value is the file's function, and the parameter calls it.
    let python = "import dlt\ndef e():\n    return spark.readStream.table('a')\n@dlt.table\ndef a(e=e):\n    return spark.read.table('r').join(e())\n";
    assert!(text(python).contains("\n@dp.table\n"), "{python}");
    // `match d:` reads `d`, and `case d:` sets it.
    for (lines, streaming) in [
        ("match d:\n        case 1: pass", true),
        ("match x:\n        case A(d): pass", false),
        ("match x:\n        case d: pass", false),
        ("match = 1", true),
    ] {
        let python = format!(
            "import dlt\nfrom pyspark.sql.functions import *\nd = spark.readStream.table('s')\n@dlt.table\ndef a(x):\n    {lines}\n    return spark.table('t').join(d)\n"
        );
        assert_eq!(
            text(&python).contains("\n@dp.table\n"),
            streaming,
            "{python}"
        );
        assert!(
            !text(&python).contains("\n@dp.materialized_view\n"),
            "{python}"
        );
    }
    // The parameter of a function within the function hides the file's variable there.
    for inner in ["async def b(d)", "def b[T](d)", "async def b[T](d: T)"] {
        let python = format!(
            "import dlt\nd = spark.readStream.table('s')\n@dlt.table\ndef a():\n    {inner}:\n        return d\n    return spark.table('t')\n"
        );
        assert!(!text(&python).contains("\n@dp.table\n"), "{python}");
    }
    // A variable of the function around this one hides a built-in name.
    let python = "import dlt\ndef make():\n    filter = spark.readStream.table('e')\n    @dlt.table\n    def a():\n        return spark.read.table('r').join(filter)\n";
    assert!(!text(python).contains("@dp.materialized_view"), "{python}");
    // What a docstring says is no read.
    for doc in [
        "\"\"\"Ingest from stream events.\"\"\"",
        "'SELECT * FROM STREAM events'",
        "\"\"\"\n    Rows from stream sources, don't touch.\n    \"\"\"",
    ] {
        let python = format!(
            "import dlt\n@dlt.table\ndef a():\n    {doc}\n    return spark.read.table('s')\n"
        );
        assert!(
            text(&python).contains("\n@dp.materialized_view\n"),
            "{python}"
        );
    }
    // The function's own variable hides the file's.
    for set in [
        "d = spark.read.table('b')",
        "[d] = x",
        "d = c = x",
        "c = d = x",
        "d, c.b = x",
        "c[0], d = x",
        "(c, [*d]) = x",
        "c = 1; d = x",
        "if x: d = x",
        "d: DataFrame = x",
        "with x as (c, d): pass",
        "with x as [c, d]: pass",
        "c = 1; d += x",
        "if x: d += x",
    ] {
        let python = format!(
            "import dlt\nd = spark.readStream.table('s')\n@dlt.table\ndef a(x, c):\n    {set}\n    return spark.table('t').join(d)\n"
        );
        assert!(
            text(&python).contains("\n@dp.materialized_view\n"),
            "{python}"
        );
    }
    // These set no variable `d`.
    for set in [
        "d.b = x",
        "d[0] = x",
        "c[d] = x",
        "c = d == x",
        "f(d=x)",
        "class A: d = 1",
        "with x as d.b: pass",
        "with x as d[0]: pass",
    ] {
        let python = format!(
            "import dlt\nd = spark.readStream.table('s')\n@dlt.table\ndef a(x, c):\n    {set}\n    return spark.table('t').join(d)\n"
        );
        assert!(
            !text(&python).contains("\n@dp.materialized_view\n"),
            "{python}"
        );
    }
}

#[test]
fn a_list_that_loses_every_item_loses_its_last_comma() {
    let python = "import dlt\n@dlt.table(\n    table_properties={'pipelines.autoOptimize.managed': 'true',},\n)\ndef a():\n    return spark.read.table('s')\n";
    let new = text(python);
    assert!(new.contains("table_properties={}"), "{new}");
    let python =
        "import dlt\n@dlt.table(temporary=False,)\ndef a():\n    return spark.read.table('s')\n";
    let new = text(python);
    assert!(new.contains("@dp.materialized_view()\n"), "{new}");
}

/// Whether the converter takes the one table function of the file for a batch.
fn is_batch(before: &str, value: &str) -> bool {
    let python = format!("import dlt\n{before}\n@dlt.table\ndef output():\n    return {value}\n");
    text(&python).contains("\n@dp.materialized_view\n")
}

#[test]
fn the_values_in_a_text_decide_what_it_reads() {
    let stream = "S = 'STREAM(events)'";
    for (before, value) in [
        (stream, "spark.sql(f'SELECT * FROM {S}')"),
        (stream, "spark.sql(f'SELECT * FROM {S!s:>20}')"),
        (stream, "spark.sql('SELECT * FROM {}'.format(S))"),
        (stream, "spark.sql('SELECT * FROM {0}'.format(S))"),
        (stream, "spark.sql('SELECT * FROM {t}'.format(t=S))"),
        (stream, "spark.sql('SELECT * FROM %s' % S)"),
        (
            stream,
            "spark.sql('SELECT * FROM %s WHERE a = %s' % (S, 1))",
        ),
        (stream, "spark.sql('SELECT * FROM ' + S)"),
        (stream, "spark.sql('SELECT * FROM ' f'{S}')"),
        ("", "spark.sql('SELECT * FROM STR' 'EAM(events)')"),
        ("", "spark.sql('SELECT * FROM STR' + 'EAM(events)')"),
        (
            "",
            "spark.sql(('SELECT * FROM STR'\n        'EAM(events)'))",
        ),
        ("P = 'STR'", "spark.sql(f'SELECT * FROM {P}EAM(events)')"),
        ("P = 'EAM(b)'", "spark.sql(f'SELECT * FROM STR{P}')"),
        ("P = 'STREAM'", "spark.sql(f'SELECT * FROM {P}(events)')"),
        ("", "spark.sql(f'SELECT * FROM {source}')"),
        ("from helpers import S", "spark.sql(f'SELECT * FROM {S}')"),
        (
            "S = 'a'\nS = 'STREAM(b)'",
            "spark.sql(f'SELECT * FROM {S}')",
        ),
        ("S = 'a'\nexec(code)", "spark.sql(f'SELECT * FROM {S}')"),
        ("", "spark.sql('SELECT * FROM {t}'.format(**options))"),
        // Escapes are read as Python reads them.
        ("", r"spark.sql('SELECT * FROM STR\x45AM(events)')"),
        ("", r"spark.sql('SELECT * FROM STR\u0045AM(events)')"),
        ("", r"spark.sql('SELECT * FROM STR\U00000045AM(events)')"),
        ("", r"spark.sql('SELECT * FROM STR\105AM(events)')"),
        (
            "",
            r"spark.sql('SELECT * FROM STR\N{LATIN CAPITAL LETTER E}AM(events)')",
        ),
        ("", r"spark.sql(f'SELECT * FROM STR\x45AM(events)')"),
        // A whole query that the file does not show, also when the text is not in the call itself.
        (
            "from helpers import query\nQ = '{}'.format(query)",
            "spark.sql(Q)",
        ),
        ("from helpers import query\nQ = f'{query}'", "spark.sql(Q)"),
        (
            "from helpers import query\nQ: str = f'{query}'",
            "spark.sql(Q)",
        ),
        (
            "from helpers import query\nQ, R = f'{query}', 1",
            "spark.sql(Q)",
        ),
        (
            "from helpers import query\nQ = ''\nQ += f'{query}'",
            "spark.sql(Q)",
        ),
        (
            "from helpers import query",
            "spark.sql(('{}'.format(query)))",
        ),
        ("from helpers import query", "spark.sql((f'{query}'))"),
        (
            "from helpers import query\nfrom textwrap import dedent\nQ = dedent(f'{query}')",
            "spark.sql(Q)",
        ),
        (
            "from helpers import query\nQ = str(f'{query}')",
            "spark.sql(Q)",
        ),
        (
            "from helpers import query\ndef run(q):\n    return spark.sql(q)",
            "run(f'{query} LIMIT 5')",
        ),
        (
            "",
            r"spark.sql(f'SELECT * FROM STR\N{LATIN CAPITAL LETTER E}AM(events)')",
        ),
        ("", "spark.sql('SELECT * FROM STR\\\nEAM(events)')"),
        ("", r"spark.sql('SELECT \'é\' FROM STR\x45AM(events)')"),
    ] {
        assert!(!is_batch(before, value), "{before}: {value}");
    }
}

#[test]
fn a_text_whose_values_are_shown_or_name_a_part_is_a_batch() {
    for (before, value) in [
        ("S = 'events'", "spark.sql(f'SELECT * FROM {S}')"),
        ("S = 'events'", "spark.sql('SELECT * FROM %s' % S)"),
        ("S = 'events'", "spark.sql('SELECT * FROM {}'.format(S))"),
        ("S = 'events'", "spark.sql('SELECT * FROM ' + S)"),
        ("S = 'a'\nS = 'b'", "spark.sql(f'SELECT * FROM {S}')"),
        ("", "spark.sql(f'SELECT * FROM {catalog}.events')"),
        ("", "spark.sql(f'SELECT {columns} FROM events')"),
        ("", "spark.sql(f'SELECT * FROM events WHERE day = {day}')"),
        ("", "spark.sql('SELECT * ' 'FROM events')"),
        ("", "spark.sql('SELECT * ' + 'FROM events')"),
        ("", "spark.read.table('a').withColumn('b', lit('stream'))"),
        ("", "spark.read.table(f'{catalog}.stream')"),
        (
            "",
            r"spark.sql(r'SELECT * FROM a WHERE b = \'STR\x45AM(c)\'')",
        ),
        ("", r"spark.sql('SELECT * FROM \x65vents')"),
        ("from helpers import t", "spark.read.table(f'{t}')"),
        ("read_stream = spark.read.table('b')", "read_stream"),
        ("readStream = spark.read.table('b')", "readStream"),
        // An escaped backslash starts no escape, and an unknown one stays.
        ("", r"spark.sql('SELECT \'STR\\x45AM(b)\' FROM events')"),
        (
            "",
            r"spark.sql('SELECT \'\d\x4\u12\U00110000\8\777é\' FROM events')",
        ),
        ("", r"spark.sql(f'SELECT \'\N{BULLET}\' FROM events')"),
        // These texts are no queries.
        (
            "from helpers import n",
            "spark.table('b').withColumn('c', lit(f'{n} rows'))",
        ),
        (
            "from helpers import n",
            "spark.table('b').select([f'{c}' for c in n])",
        ),
    ] {
        assert!(is_batch(before, value), "{before}: {value}");
    }
}

#[test]
fn a_text_that_no_query_is_made_of_decides_nothing() {
    for line in [
        "print(f'{n} rows')",
        "emit(f'{n} rows')",
        "assert True, f'{n} rows'",
        "names = [f'{n}' for c in (1, 2)]",
        "options = {'comment': f'{n} table'}",
    ] {
        let python = format!(
            "import dlt\nfrom helpers import n\ndef emit(a):\n    print(a)\n@dlt.table\ndef output():\n    {line}\n    return spark.read.table('b')\n"
        );
        assert!(
            text(&python).contains("\n@dp.materialized_view\n"),
            "{python}"
        );
    }
}

#[test]
fn a_stream_reader_under_another_name_is_no_batch() {
    for (before, value) in [
        (
            "from dlt import read_stream\nload = read_stream",
            "load('b')",
        ),
        ("from dlt import read_stream as rs\nload = rs", "load('b')"),
        ("from dlt import *\nload = read_stream", "load('b')"),
        ("from dlt import read_stream", "call(read_stream, 'b')"),
        ("", "reader.read_stream('b')"),
        ("", "spark.readStream.table('b')"),
        (
            "class Session:\n    def readStream(self):\n        return spark.read",
            "session.readStream().table('b')",
        ),
        (
            "setattr(DataFrame, name, load)",
            "spark.readStream.table('b')",
        ),
    ] {
        assert!(!is_batch(before, value), "{before}: {value}");
    }
}

#[test]
fn a_stream_reader_of_a_star_import_is_a_stream() {
    for (before, stream) in [
        ("from dlt import *", true),
        ("from dlt import *\nfrom helpers import *", false),
        (
            "from dlt import *\ndef read_stream(a):\n    return spark.read.table(a)",
            false,
        ),
    ] {
        let python = format!(
            "import dlt\n{before}\n@dlt.table\ndef output():\n    return read_stream('b')\n"
        );
        assert_eq!(text(&python).contains("\n@dp.table\n"), stream, "{python}");
    }
    // The parameter of the function around this one hides the import.
    let python = "import dlt\nfrom dlt import *\ndef make(read_stream):\n    @dlt.table\n    def output():\n        return read_stream('b')\n";
    assert!(!text(python).contains("@dp.table"), "{python}");
}

#[test]
fn a_replaced_method_reads_what_its_new_function_reads() {
    let load = "from pyspark.sql import DataFrame\ndef load(self):\n    return spark.readStream.table('e')\n";
    for (set, value) in [
        ("DataFrame.table = load", "spark.table('b').table()"),
        ("DataFrame.sql = load", "spark.table('b').sql()"),
        ("DataFrame.range = load", "spark.table('b').range()"),
        ("setattr(DataFrame, name, load)", "spark.table('b').table()"),
        (
            "DataFrame.events = property(load)",
            "spark.table('b').join(spark.table('c').events, 'id')",
        ),
    ] {
        assert!(!is_batch(&format!("{load}{set}"), value), "{set}: {value}");
        assert!(is_batch(load, value), "{value}");
    }
}

#[test]
fn a_name_from_an_unknown_module_is_not_hidden_by_a_comprehension() {
    let star = "from helpers import *";
    for lines in [
        "x = [events for events in ()]",
        "x = lambda events: events",
        "x = [a for a in events]",
    ] {
        let python = |after: &str| {
            format!(
                "import dlt\n{star}\n@dlt.table\ndef output():\n    {lines}\n    return spark.table('b'){after}\n"
            )
        };
        let joined = text(&python(".join(events, 'id')"));
        assert!(!joined.contains("\n@dp.materialized_view\n"), "{joined}");
    }
    for value in [
        "[spark.table('b') for events in () if events]",
        "spark.table('b').transform(lambda events: events)",
        "spark.table('b').transform(lambda a, events=1: a.limit(events))",
    ] {
        assert!(is_batch(star, value), "{value}");
    }
}

#[test]
fn a_computed_assignment_may_set_any_name() {
    for name in ["math", "filter", "spark"] {
        let value = format!("spark.table('b').join({name}, 'id')");
        let import = "import math";
        assert!(is_batch(import, &value), "{name}");
        let computed = format!("{import}\nexec(\"{name} = spark.readStream.table('e')\")");
        assert!(!is_batch(&computed, &value), "{name}");
    }
}

#[test]
fn a_change_through_another_name_is_seen() {
    let list = "frames = [spark.read.table('b')]";
    let stream = "spark.readStream.table('e')";
    for change in [
        format!("alias = frames\nalias[0] = {stream}"),
        format!("alias = other = frames\nother.append({stream})"),
        format!("alias = {{'a': frames}}\nalias['a'][0] = {stream}"),
        format!("for alias in [frames]:\n    alias[0] = {stream}"),
        format!("def change(alias):\n    alias[0] = {stream}\nchange(frames)"),
        format!("def change(a, alias):\n    alias[0] = {stream}\nchange(1, alias=frames)"),
        format!("def change(alias=frames):\n    alias[0] = {stream}\nchange()"),
        format!("def change(*alias):\n    alias[0][0] = {stream}\nchange(1, frames)"),
    ] {
        let before = format!("{list}\n{change}");
        assert!(!is_batch(&before, "frames[0]"), "{before}");
    }
    for other in [
        "",
        "alias = frames",
        "others = []\nothers.append(1)",
        "count = len(frames)\ncounts = {}\ncounts['a'] = count",
        "def change(alias):\n    alias[0] = 1\nchange([])",
    ] {
        let before = format!("{list}\n{other}");
        assert!(is_batch(&before, "frames[0]"), "{before}");
    }
}
