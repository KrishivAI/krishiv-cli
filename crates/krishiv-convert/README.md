# krishiv-convert

Compatibility with Databricks pipeline source files: reads the SQL and Python of a pipeline written for Databricks
and writes files for open Spark's declarative pipelines, which Krishiv runs, with a report of every change.

The report gives each construct one outcome:

| Outcome | What it means |
|---|---|
| translated | The new text means the same. |
| translated with a difference | The pipeline runs; the note says what differs. |
| not translated | Left in the file as written; the note says why and what to do. |
| not recognised | Left in the file as written; the converter does not know it. |

Two rules decide the outcome:

- **Nothing is weakened in silence.** What decides which rows a table holds, or who may read them, is never removed.
  Without an equal it stays as written, so the pipeline fails to start instead of giving other data.
- **No user code is run.** Files are read as text. What is computed at run time is reported, not guessed.

## What is translated

| In the source | Written as |
|---|---|
| `import dlt`, `@dlt.table` | `from pyspark import pipelines as dp`; `@dp.table` when the function reads a stream, else `@dp.materialized_view` |
| `@dlt.view` | `@dp.temporary_view` |
| `dlt.read`, `dlt.read_stream` | `spark.read.table`, `spark.readStream.table` |
| `apply_changes(...)` | `create_auto_cdc_flow(...)` with named arguments: the order differs in open Spark |
| `CREATE OR REFRESH ...`, `CREATE LIVE TABLE`, `CREATE STREAMING LIVE TABLE` | `CREATE MATERIALIZED VIEW`, `CREATE STREAMING TABLE` |
| `APPLY CHANGES INTO s.t` | `CREATE FLOW s_t AS AUTO CDC INTO s.t` |
| `LIVE.` before a table's name | removed; anywhere else it is left and reported |
| An expectation that only warns | a check beside the pipeline |

An expectation that drops rows or fails the update is not translated: a check only warns. Row filters, column masks,
flows that run once, `IGNORE NULL UPDATES` and Auto Loader are not translated either. Nor are private and temporary
tables: everyone who may read the schema would see them.

A Python function becomes `table` when it reads a stream, and `materialized_view` when it does not. When the reader
cannot tell, `dlt.table` stays and the report says so: a wrong guess could give other data without an error.
It cannot tell when the function uses a name that the file does not explain, such as a helper from another module.

The mapping follows the public Databricks documentation (read in December 2026) and Spark 4.3.0's grammar and
`pyspark.pipelines`. `CREATE LIVE TABLE`, `CREATE LIVE VIEW` and `APPLY CHANGES INTO` are older forms that the current
documentation no longer describes.

## A whole project

`Project::convert` reads one of these, and `krishiv convert <FILE> [DIR]` is the command for it:

- a Databricks bundle: its folder, or its `databricks.yml` or `databricks.yaml`;
- the settings of one pipeline, as YAML or as the JSON the Databricks API returns;
- a `.py` or `.sql` file, or a folder of them. Settings files in such a folder are not read, only reported.

The result is a project folder with one pipeline folder each, the checks beside them, and the report as
`migration-report.md` and `migration-report.json`. Only files in the input's own folder are read; links, hidden files and
folders, and a project that this converter wrote there are left out. A notebook has to be
exported as a source file first.

`--check` prints the report and writes nothing. The exit code is 0, 1 when the command failed or `--check` found
something that does not carry over, and 2 for wrong use. With `--json` the report is one JSON object, and so is an
error, on stderr.

The project commands (`krishiv plan`, `krishiv deploy`) do not accept `pipeline/...` yet, so the result cannot be
deployed with them today. A library path that starts with `../` is reported as not translated when a settings file is
given alone: give the bundle's folder instead.

## Use

```rust
let converted = krishiv_convert::convert_sql(
    "orders.sql",
    "CREATE OR REFRESH STREAMING TABLE orders AS SELECT * FROM STREAM(LIVE.raw)",
);
assert_eq!(
    converted.text,
    "CREATE STREAMING TABLE orders AS SELECT * FROM STREAM(raw)"
);
```

Databricks is a trademark of Databricks, Inc. This project is not affiliated with it.

Licensed under the Apache License, Version 2.0.
