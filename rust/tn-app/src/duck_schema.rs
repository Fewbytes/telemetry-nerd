//! The DuckDB schema of `series.duckdb`, verbatim from `datasets/db.py` (the data dir is shared
//! with the Python daemon, so both create and migrate it the same way).

pub const SCHEMA: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS series (series_id VARCHAR PRIMARY KEY, labels VARCHAR NOT NULL)"#,
    r#"CREATE TABLE IF NOT EXISTS cache_chunks (
        qkey VARCHAR, chunk_start BIGINT, fetched_at BIGINT, immutable BOOLEAN,
        PRIMARY KEY (qkey, chunk_start))"#,
    r#"CREATE TABLE IF NOT EXISTS cache_buckets (
        qkey VARCHAR, chunk_start BIGINT, ts_ms BIGINT, series_id VARCHAR,
        avg DOUBLE, min DOUBLE, max DOUBLE, count BIGINT)"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS partial BIGINT DEFAULT 0"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS failed VARCHAR"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS notes VARCHAR"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS covered_to BIGINT"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS stale_ended VARCHAR"#,
    r#"ALTER TABLE cache_chunks ADD COLUMN IF NOT EXISTS reset_cells VARCHAR"#,
    r#"CREATE TABLE IF NOT EXISTS datasets (id VARCHAR PRIMARY KEY, meta VARCHAR NOT NULL)"#,
    r#"CREATE TABLE IF NOT EXISTS dataset_rows (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR,
        avg DOUBLE, min DOUBLE, max DOUBLE, count BIGINT)"#,
    r#"CREATE TABLE IF NOT EXISTS dist_rows (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR,
        bucket_lo DOUBLE, bucket_hi DOUBLE, count DOUBLE)"#,
    r#"CREATE TABLE IF NOT EXISTS dist_columns (
        dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR, n DOUBLE)"#,
    r#"CREATE TABLE IF NOT EXISTS sample_values (
        dataset_id VARCHAR, column_ix INTEGER, label VARCHAR, value DOUBLE)"#,
    r#"ALTER TABLE sample_values ADD COLUMN IF NOT EXISTS row_label VARCHAR"#,
    r#"ALTER TABLE sample_values ADD COLUMN IF NOT EXISTS row_ix INTEGER"#,
    r#"UPDATE sample_values SET row_ix = o.n FROM (
        SELECT rowid AS rid, row_number() OVER (
            PARTITION BY dataset_id, column_ix ORDER BY rowid) - 1 AS n
        FROM sample_values WHERE row_ix IS NULL) o
       WHERE sample_values.rowid = o.rid"#,
    r#"ALTER TABLE dataset_rows ADD COLUMN IF NOT EXISTS lo DOUBLE"#,
    r#"ALTER TABLE dataset_rows ADD COLUMN IF NOT EXISTS hi DOUBLE"#,
    r#"CREATE TABLE IF NOT EXISTS op_statistics (
        dataset VARCHAR, name VARCHAR, method VARCHAR, value DOUBLE, source VARCHAR,
        PRIMARY KEY (dataset, name, method, value, source))"#,
    r#"ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS lo DOUBLE"#,
    r#"ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS hi DOUBLE"#,
    r#"ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS exact BOOLEAN"#,
    r#"ALTER TABLE op_statistics ADD COLUMN IF NOT EXISTS params VARCHAR"#,
    r#"CREATE TABLE IF NOT EXISTS store_facts (key VARCHAR PRIMARY KEY, value VARCHAR NOT NULL)"#,
];
