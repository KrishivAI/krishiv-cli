// SPDX-License-Identifier: Apache-2.0
//! What becomes of a table property, in SQL and in Python alike.

use crate::report::Outcome;

/// The rule for one property.
pub(crate) struct Property {
    pub outcome: Outcome,
    pub note: &'static str,
    /// Whether the property stays in the converted file.
    pub keep: bool,
}

pub(crate) fn property(key: &str) -> Property {
    let rule = |outcome, keep, note| Property {
        outcome,
        note,
        keep,
    };
    match key {
        "pipelines.reset.allowed" | "quality" => rule(Outcome::Translated, true, ""),
        "pipelines.trigger.interval" => rule(
            Outcome::Different,
            false,
            "removed: set the table's freshness target instead. A target says how old the data may get, not how often to run",
        ),
        "pipelines.autoOptimize.zOrderCols" => rule(
            Outcome::Different,
            false,
            "removed: there is no Z-order. Cluster the table by these columns (`CLUSTER BY`, `cluster_by`) if queries filter on them",
        ),
        "pipelines.autoOptimize.managed" => rule(
            Outcome::Different,
            false,
            "removed: table maintenance is set for the catalog, not per table",
        ),
        _ if key.starts_with("delta.") => rule(Outcome::Different, false, delta(key)),
        _ => rule(
            Outcome::NotRecognised,
            true,
            "kept as a plain table property: nothing acts on it",
        ),
    }
}

/// A Delta setting has no meaning on an Iceberg table; the note names the setting that does the same job.
fn delta(key: &str) -> &'static str {
    match key {
        "delta.enableChangeDataFeed" => {
            "removed: an Iceberg table's changes are read from its snapshots, with nothing to turn on"
        }
        "delta.enableDeletionVectors" => {
            "removed: the Iceberg settings are `write.delete.mode`, `write.update.mode` and `write.merge.mode` = `merge-on-read`"
        }
        "delta.deletedFileRetentionDuration" | "delta.logRetentionDuration" => {
            "removed: the Iceberg setting is `history.expire.max-snapshot-age-ms`"
        }
        "delta.columnMapping.mode" | "delta.minReaderVersion" | "delta.minWriterVersion" => {
            "removed: Iceberg tracks columns by id, so renames and drops need no setting"
        }
        "delta.targetFileSize" => {
            "removed: the Iceberg setting is `write.target-file-size-bytes`, in bytes"
        }
        "delta.autoOptimize.autoCompact"
        | "delta.autoOptimize.optimizeWrite"
        | "delta.autoOptimize" => {
            "removed: small files are compacted by the catalog's table maintenance"
        }
        _ => "removed: a setting of Delta tables; the converted table is an Iceberg table",
    }
}
