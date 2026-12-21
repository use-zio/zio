//! P3 数据库提供者（ADR-046 决定 5／7，zioge.org 外部环境契约 database
//! 行）：本地 SQLite 与真实外部 PostgreSQL。驱动归可信宿主，不进入语言
//! 核心；连接串来自镜像外的部署绑定，绝不进入镜像、日志或错误文案。
//!
//! 三类状态前置（plan §5.4）分别检查，检查只读不写，恢复是显式准备
//! 动作（prepare，P4），连接时绝不自动覆盖：
//!
//! - **兼容状态**：schema 版本表、必需表／列、必需扩展（PostgreSQL），
//!   全部只读元数据查询；不满足 → `schema-incompatible:`。
//! - **业务前置**：具名数据集（精确行数 / 初始化标记行），不满足 →
//!   `missing-dataset:`。
//! - **精确快照**：外部制品 sha256 记录。SQLite 文件库直接对库文件
//!   摘要比对；不匹配 → `snapshot-mismatch:`，绝不自动恢复。PostgreSQL
//!   的制品恢复属于 prepare，此处如实报告"已声明，未校验"。
//!
//! 连接失败 → `connection-failed:`（不含连接串；只含 host:port/dbname
//! 等安全标识）。检查成功不构成永久锁——运行期仍处理断连与权限撤销。

use std::path::Path;

use sha2::{Digest, Sha256};
use zio_core::error::EvalError;
use zio_zioge::bindings::Binding;
use zio_zioge::{ExternalEntry, ZData};

use super::validate_sql_identifier;

/// 数据库驱动枚举（与契约 :driver、绑定 provider 对齐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseDriver {
    Sqlite,
    Postgres,
}

impl DatabaseDriver {
    pub fn as_str(self) -> &'static str {
        match self {
            DatabaseDriver::Sqlite => "sqlite",
            DatabaseDriver::Postgres => "postgres",
        }
    }
}

/// 一个已验证的数据库连接目标。`target` 对 SQLite 是库文件路径或
/// `:memory:`，对 PostgreSQL 是连接串（敏感：绝不打印——Debug 只出
/// 驱动与逻辑 id）。
#[derive(Clone)]
pub struct DatabaseTarget {
    pub id: String,
    pub driver: DatabaseDriver,
    pub target: String,
}

impl std::fmt::Debug for DatabaseTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseTarget")
            .field("id", &self.id)
            .field("driver", &self.driver.as_str())
            .finish_non_exhaustive()
    }
}

/// 一次检查的可观察结果（全部安全标识，无凭据）。
#[derive(Debug, Clone, PartialEq)]
pub struct CheckOutcome {
    pub category: &'static str,
    pub name: String,
    pub detail: String,
}

/// check 的返回：观察到的状态。任何一类不满足都以类型化错误返回
/// （见模块头），成功项在这里留痕。
#[derive(Debug, Clone, Default)]
pub struct DatabaseState {
    pub id: String,
    pub driver: &'static str,
    /// 连接安全标识（SQLite：文件路径或 :memory:；PostgreSQL：
    /// host:port/dbname）。不含凭据。
    pub connection: String,
    /// 观察到的 schema 版本（声明了版本检查且读到时）。
    pub schema_version: Option<String>,
    pub checks: Vec<CheckOutcome>,
}

// ── 契约检查计划 ─────────────────────────────────────────────────

struct VersionCheck {
    table: String,
    column: String,
    expected: String,
}

struct DatasetCheck {
    name: String,
    kind: DatasetKind,
}

enum DatasetKind {
    /// 精确行数。
    Rows(i64),
    /// 初始化标记行存在性（列 = 值，参数化查询）。
    Marker { column: String, value: String },
}

struct DatabasePlan {
    version: Option<VersionCheck>,
    tables: Vec<String>,
    columns: Vec<(String, Vec<String>)>,
    extensions: Vec<String>,
    datasets: Vec<DatasetCheck>,
    snapshot_sha256: Option<String>,
}

impl DatabasePlan {
    /// 从契约条目解析检查计划。:schema 子形状在此冻结（provider 级）：
    /// `:version {:table :column :expected}`、`:tables [..]`、
    /// `:columns {table [..]}`、`:snapshot {:sha256}`；未知子键拒绝。
    fn parse(entry: &ExternalEntry, what: &str) -> Result<Self, EvalError> {
        let path = format!("{what}: external resource {:?}", entry.id);
        let mut plan = DatabasePlan {
            version: None,
            tables: Vec::new(),
            columns: Vec::new(),
            extensions: Vec::new(),
            datasets: Vec::new(),
            snapshot_sha256: None,
        };
        if let Some(schema) = entry.map_field("schema") {
            for (key, value) in schema {
                match key.as_str() {
                    "version" => {
                        let map = value.as_map().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :version must be a keyword map"
                            ))
                        })?;
                        for sub in map.keys() {
                            if !matches!(sub.as_str(), "table" | "column" | "expected") {
                                return Err(EvalError::custom(format!(
                                    "invalid-input: {path}: unknown :schema :version field :{sub} (allowed: table, column, expected)"
                                )));
                            }
                        }
                        let field = |name: &str| -> Result<String, EvalError> {
                            map.get(name)
                                .and_then(ZData::as_str)
                                .map(str::to_string)
                                .ok_or_else(|| {
                                    EvalError::custom(format!(
                                        "invalid-input: {path}: :schema :version :{name} must be a string"
                                    ))
                                })
                        };
                        let table = field("table")?;
                        let column = field("column")?;
                        let expected = field("expected")?;
                        validate_sql_identifier(&table).map_err(|_| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :version :table {table:?} is not a plain SQL identifier"
                            ))
                        })?;
                        validate_sql_identifier(&column).map_err(|_| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :version :column {column:?} is not a plain SQL identifier"
                            ))
                        })?;
                        plan.version = Some(VersionCheck {
                            table,
                            column,
                            expected,
                        });
                    }
                    "tables" => {
                        let items = value.as_vec().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :tables must be a vector of strings"
                            ))
                        })?;
                        for item in items {
                            let name = item.as_str().ok_or_else(|| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :schema :tables entries must be strings"
                                ))
                            })?;
                            validate_sql_identifier(name).map_err(|_| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :schema :tables {name:?} is not a plain SQL identifier"
                                ))
                            })?;
                            plan.tables.push(name.to_string());
                        }
                    }
                    "columns" => {
                        let map = value.as_map().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :columns must be a keyword map"
                            ))
                        })?;
                        for (table, columns) in map {
                            validate_sql_identifier(table).map_err(|_| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :schema :columns {table:?} is not a plain SQL identifier"
                                ))
                            })?;
                            let items = columns.as_vec().ok_or_else(|| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :schema :columns :{table} must be a vector of strings"
                                ))
                            })?;
                            let mut required = Vec::new();
                            for item in items {
                                let column = item.as_str().ok_or_else(|| {
                                    EvalError::custom(format!(
                                        "invalid-input: {path}: :schema :columns :{table} entries must be strings"
                                    ))
                                })?;
                                validate_sql_identifier(column).map_err(|_| {
                                    EvalError::custom(format!(
                                        "invalid-input: {path}: :schema :columns {column:?} is not a plain SQL identifier"
                                    ))
                                })?;
                                required.push(column.to_string());
                            }
                            plan.columns.push((table.clone(), required));
                        }
                    }
                    "snapshot" => {
                        let map = value.as_map().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :snapshot must be a keyword map"
                            ))
                        })?;
                        for sub in map.keys() {
                            if sub != "sha256" {
                                return Err(EvalError::custom(format!(
                                    "invalid-input: {path}: unknown :schema :snapshot field :{sub} (allowed: sha256)"
                                )));
                            }
                        }
                        let sha256 = map.get("sha256").and_then(ZData::as_str).ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :schema :snapshot :sha256 must be a string"
                            ))
                        })?;
                        if sha256.len() != 64
                            || !sha256
                                .chars()
                                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                        {
                            return Err(EvalError::custom(format!(
                                "invalid-input: {path}: :schema :snapshot :sha256 must be 64 lowercase hex characters"
                            )));
                        }
                        plan.snapshot_sha256 = Some(sha256.to_string());
                    }
                    other => {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: unknown :schema field :{other} (allowed: version, tables, columns, snapshot)"
                        )));
                    }
                }
            }
        }
        // :extensions 是 postgres 侧必需扩展清单（kind 字段表冻结）。
        if let Some(items) = entry.str_vec_field("extensions") {
            for name in items {
                validate_sql_identifier(name).map_err(|_| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :extensions {name:?} is not a plain SQL identifier"
                    ))
                })?;
                plan.extensions.push(name.to_string());
            }
        }
        // :datasets 条目子形状：{:name :rows N} 或 {:name :marker {:column :value}}。
        if let Some(items) = entry.vec_field("datasets") {
            for item in items {
                let map = item.as_map().ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets entries must be keyword maps"
                    ))
                })?;
                for sub in map.keys() {
                    if !matches!(sub.as_str(), "name" | "rows" | "marker") {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: unknown :datasets field :{sub} (allowed: name, rows, marker)"
                        )));
                    }
                }
                let name = map.get("name").and_then(ZData::as_str).ok_or_else(|| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets entries require a string :name"
                    ))
                })?;
                validate_sql_identifier(name).map_err(|_| {
                    EvalError::custom(format!(
                        "invalid-input: {path}: :datasets {name:?} is not a plain SQL identifier"
                    ))
                })?;
                let kind = match (map.get("rows"), map.get("marker")) {
                    (Some(rows), None) => {
                        let expected = rows.as_int().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :datasets {name:?} :rows must be an integer"
                            ))
                        })?;
                        DatasetKind::Rows(expected)
                    }
                    (None, Some(marker)) => {
                        let marker_map = marker.as_map().ok_or_else(|| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :datasets {name:?} :marker must be a keyword map"
                            ))
                        })?;
                        for sub in marker_map.keys() {
                            if !matches!(sub.as_str(), "column" | "value") {
                                return Err(EvalError::custom(format!(
                                    "invalid-input: {path}: unknown :marker field :{sub} (allowed: column, value)"
                                )));
                            }
                        }
                        let column = marker_map
                            .get("column")
                            .and_then(ZData::as_str)
                            .ok_or_else(|| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :datasets {name:?} :marker :column must be a string"
                                ))
                            })?;
                        let value = marker_map
                            .get("value")
                            .and_then(ZData::as_str)
                            .ok_or_else(|| {
                                EvalError::custom(format!(
                                    "invalid-input: {path}: :datasets {name:?} :marker :value must be a string"
                                ))
                            })?;
                        validate_sql_identifier(column).map_err(|_| {
                            EvalError::custom(format!(
                                "invalid-input: {path}: :marker :column {column:?} is not a plain SQL identifier"
                            ))
                        })?;
                        DatasetKind::Marker {
                            column: column.to_string(),
                            value: value.to_string(),
                        }
                    }
                    (Some(_), Some(_)) => {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: :datasets {name:?} carries both :rows and :marker"
                        )));
                    }
                    (None, None) => {
                        return Err(EvalError::custom(format!(
                            "invalid-input: {path}: :datasets {name:?} requires :rows or :marker"
                        )));
                    }
                };
                plan.datasets.push(DatasetCheck {
                    name: name.to_string(),
                    kind,
                });
            }
        }
        Ok(plan)
    }
}

// ── 绑定 ─────────────────────────────────────────────────────────

/// 把契约条目 × 绑定落成连接目标。驱动来自契约，必须与绑定 provider
/// 一致；连接目标来自绑定的 :ref（镜像外）。此处不接触任何资源。
pub fn bind_database(
    entry: &ExternalEntry,
    binding: &Binding,
    what: &str,
) -> Result<DatabaseTarget, EvalError> {
    let path = format!("{what}: external resource {:?}", entry.id);
    let driver_text = entry.str_field("driver").ok_or_else(|| {
        EvalError::custom(format!(
            "invalid-input: {path}: database contract requires :driver"
        ))
    })?;
    let driver = match driver_text {
        "sqlite" => DatabaseDriver::Sqlite,
        "postgres" => DatabaseDriver::Postgres,
        other => {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: unsupported :driver {other:?} (delivered: sqlite, postgres)"
            )));
        }
    };
    let expected = match driver {
        DatabaseDriver::Sqlite => zio_zioge::bindings::Provider::Sqlite,
        DatabaseDriver::Postgres => zio_zioge::bindings::Provider::Postgres,
    };
    if binding.provider != expected {
        return Err(EvalError::custom(format!(
            "invalid-input: {path}: contract driver {driver_text:?} does not match binding provider {:?}",
            binding.provider.as_str()
        )));
    }
    if driver == DatabaseDriver::Sqlite && binding.reference != ":memory:" {
        // SQLite 目标是文件路径；:memory: 是唯一约定的非文件形式。
        let reference = Path::new(&binding.reference);
        if reference.is_absolute() {
            // 绝对路径是显式绑定，允许。
        } else {
            return Err(EvalError::custom(format!(
                "invalid-input: {path}: sqlite :ref must be an absolute library path or :memory:"
            )));
        }
    }
    Ok(DatabaseTarget {
        id: entry.id.clone(),
        driver,
        target: binding.reference.clone(),
    })
}

// ── SQLite 检查 ──────────────────────────────────────────────────

fn check_sqlite(
    target: &DatabaseTarget,
    plan: &DatabasePlan,
    what: &str,
) -> Result<DatabaseState, EvalError> {
    use rusqlite::OpenFlags;
    let path = format!("{what}: external resource {:?}", target.id);
    let mut state = DatabaseState {
        id: target.id.clone(),
        driver: DatabaseDriver::Sqlite.as_str(),
        connection: target.target.clone(),
        schema_version: None,
        checks: Vec::new(),
    };
    let memory = target.target == ":memory:";
    if !memory {
        // 缺文件：必需资源缺失（与 env 缺变量同一族）。
        match std::fs::metadata(&target.target) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(EvalError::custom(format!(
                    "missing-required-resource: {path}: database file {} does not exist",
                    target.target
                )));
            }
            Err(error) => {
                return Err(EvalError::custom(format!(
                    "connection-failed: {path}: {}: {error}",
                    target.target
                )));
            }
        }
    }
    // 只读连接：check 不写。连接失败与 schema 不兼容分族。
    let connection = match rusqlite::Connection::open_with_flags(
        &target.target,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(error) => {
            return Err(EvalError::custom(format!(
                "connection-failed: {path}: sqlite: {error}"
            )));
        }
    };

    // 连接探针：任何声明的检查都建立在库文件真的是 SQLite 之上——
    // 损坏文件在首条语句暴露（SQLITE_NOTADB），归入连接失败族。
    let probe: Result<i64, rusqlite::Error> =
        connection.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0));
    if let Err(error) = probe {
        return Err(EvalError::custom(format!(
            "connection-failed: {path}: sqlite probe: {error}"
        )));
    }

    // 兼容状态：版本表。
    if let Some(version) = &plan.version {
        let sql = format!(
            "SELECT \"{}\" FROM \"{}\" LIMIT 1",
            version.column, version.table
        );
        let observed: Result<String, rusqlite::Error> = connection.query_row(&sql, [], |row| {
            row.get::<_, rusqlite::types::Value>(0)
                .map(|value| match value {
                    rusqlite::types::Value::Text(text) => text,
                    rusqlite::types::Value::Integer(number) => number.to_string(),
                    rusqlite::types::Value::Real(number) => number.to_string(),
                    _ => String::new(),
                })
        });
        match observed {
            Ok(value) => {
                if value != version.expected {
                    return Err(EvalError::custom(format!(
                        "schema-incompatible: {path}: schema version {value:?} in {}.{}, contract requires {:?}",
                        version.table, version.column, version.expected
                    )));
                }
                state.schema_version = Some(value.clone());
                state.checks.push(CheckOutcome {
                    category: "compatibility",
                    name: "schema-version".to_string(),
                    detail: format!("{}={} observed", version.column, value),
                });
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: no version row in {}",
                    version.table
                )));
            }
            Err(error) if sqlite_missing_table(&error) => {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: version table {} missing",
                    version.table
                )));
            }
            Err(error) => {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: version check failed: {error}"
                )));
            }
        }
    }
    // 兼容状态：必需表。
    for table in &plan.tables {
        let present: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: required table check: {error}"
                ))
            })?;
        if present == 0 {
            return Err(EvalError::custom(format!(
                "schema-incompatible: {path}: required table {table:?} missing"
            )));
        }
        state.checks.push(CheckOutcome {
            category: "compatibility",
            name: format!("table {table}"),
            detail: "present".to_string(),
        });
    }
    // 兼容状态：必需列（只读 PRAGMA table_info）。
    for (table, required) in &plan.columns {
        let sql = format!("PRAGMA table_info(\"{table}\")");
        let mut statement = match connection.prepare(&sql) {
            Ok(statement) => statement,
            Err(error) => {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: columns of {table:?}: {error}"
                )));
            }
        };
        let observed: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: columns of {table:?}: {error}"
                ))
            })?
            .filter_map(|row| row.ok())
            .collect();
        if observed.is_empty() {
            return Err(EvalError::custom(format!(
                "schema-incompatible: {path}: required table {table:?} missing"
            )));
        }
        for column in required {
            if !observed.iter().any(|present| present == column) {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: required column {column:?} missing from table {table:?}"
                )));
            }
        }
        state.checks.push(CheckOutcome {
            category: "compatibility",
            name: format!("columns of {table}"),
            detail: format!("{} columns observed", observed.len()),
        });
    }
    // 业务前置：数据集（只读 SELECT）。
    for dataset in &plan.datasets {
        match &dataset.kind {
            DatasetKind::Rows(expected) => {
                let sql = format!("SELECT COUNT(*) FROM \"{}\"", dataset.name);
                let observed: i64 = match connection.query_row(&sql, [], |row| row.get(0)) {
                    Ok(rows) => rows,
                    Err(error) if sqlite_missing_table(&error) => {
                        return Err(EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: table missing",
                            dataset.name
                        )));
                    }
                    Err(error) => {
                        return Err(EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: {error}",
                            dataset.name
                        )));
                    }
                };
                if observed != *expected {
                    return Err(EvalError::custom(format!(
                        "missing-dataset: {path}: dataset {:?}: {} rows observed, contract requires {}",
                        dataset.name, observed, expected
                    )));
                }
                state.checks.push(CheckOutcome {
                    category: "business",
                    name: format!("dataset {}", dataset.name),
                    detail: format!("{observed} rows"),
                });
            }
            DatasetKind::Marker { column, value } => {
                let sql = format!(
                    "SELECT 1 FROM \"{}\" WHERE \"{}\" = ?1 LIMIT 1",
                    dataset.name, column
                );
                let found: Option<i64> = match connection.query_row(&sql, [value], |row| row.get(0))
                {
                    Ok(found) => Some(found),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(error) if sqlite_missing_table(&error) => {
                        return Err(EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: table missing",
                            dataset.name
                        )));
                    }
                    Err(error) => {
                        return Err(EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: {error}",
                            dataset.name
                        )));
                    }
                };
                if found.is_none() {
                    return Err(EvalError::custom(format!(
                        "missing-dataset: {path}: dataset {:?}: marker row ({} = ?) not found",
                        dataset.name, column
                    )));
                }
                state.checks.push(CheckOutcome {
                    category: "business",
                    name: format!("dataset {}", dataset.name),
                    detail: format!("marker {} present", column),
                });
            }
        }
    }
    // 精确快照：库文件摘要比对（显式恢复不在此处）。
    if let Some(expected) = &plan.snapshot_sha256 {
        if memory {
            state.checks.push(CheckOutcome {
                category: "snapshot",
                name: "sha256".to_string(),
                detail: "not applicable for :memory:".to_string(),
            });
        } else {
            let actual = file_sha256(Path::new(&target.target)).map_err(|error| {
                EvalError::custom(format!(
                    "snapshot-mismatch: {path}: {}: {error}",
                    target.target
                ))
            })?;
            if actual != *expected {
                return Err(EvalError::custom(format!(
                    "snapshot-mismatch: {path}: database file digest {actual}, snapshot records {expected} \
                     (restore is an explicit prepare action, never automatic)"
                )));
            }
            state.checks.push(CheckOutcome {
                category: "snapshot",
                name: "sha256".to_string(),
                detail: format!("database file matches snapshot {expected}"),
            });
        }
    }
    // 显式关闭：check 结束即释放连接；关闭失败可观察。
    if let Err((_, error)) = connection.close() {
        return Err(EvalError::custom(format!(
            "backend-failed: {path}: close: {error}"
        )));
    }
    Ok(state)
}

/// `no such table` 家族错误识别（SQLite 把缺表归入执行错误）。
fn sqlite_missing_table(error: &rusqlite::Error) -> bool {
    error.to_string().contains("no such table")
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", hasher.finalize()))
}

// ── PostgreSQL 检查 ──────────────────────────────────────────────

use std::str::FromStr as _;

/// 连接串脱敏：错误文案里绝不出现凭据。只保留 host/port/dbname 安全
/// 标识，并把已知密码子串从任何错误文本里抹掉。
fn postgres_safe_identity(conninfo: &str) -> String {
    match postgres::Config::from_str(conninfo) {
        Ok(config) => {
            let host = config
                .get_hosts()
                .first()
                .map(|host| match host {
                    postgres::config::Host::Tcp(host) => host.clone(),
                    #[cfg(unix)]
                    postgres::config::Host::Unix(path) => path.display().to_string(),
                })
                .unwrap_or_else(|| "?".to_string());
            let port = config.get_ports().first().copied().unwrap_or(5432);
            let db = config.get_dbname().unwrap_or("?").to_string();
            format!("{host}:{port}/{db}")
        }
        Err(_) => "(unparsable conninfo)".to_string(),
    }
}

fn postgres_password_of(conninfo: &str) -> Option<String> {
    postgres::Config::from_str(conninfo)
        .ok()
        .and_then(|config| {
            config
                .get_password()
                .map(|p| String::from_utf8_lossy(p).into_owned())
        })
}

/// 把错误文本脱敏：抹掉密码子串与任何连接串原文。
fn sanitize_db_error(message: &str, conninfo: &str) -> String {
    let mut text = message.to_string();
    if let Some(password) = postgres_password_of(conninfo) {
        if !password.is_empty() {
            text = text.replace(&password, "***");
        }
    }
    // 连接串本身若被底层库回显，整体抹掉。
    if let Some(scheme_end) = conninfo.find("://") {
        let scheme = &conninfo[..scheme_end];
        if text.contains(conninfo) {
            text = text.replace(conninfo, &format!("{scheme}://***"));
        }
    }
    text
}

fn check_postgres(
    target: &DatabaseTarget,
    plan: &DatabasePlan,
    what: &str,
) -> Result<DatabaseState, EvalError> {
    let path = format!("{what}: external resource {:?}", target.id);
    let identity = postgres_safe_identity(&target.target);
    let mut state = DatabaseState {
        id: target.id.clone(),
        driver: DatabaseDriver::Postgres.as_str(),
        connection: identity.clone(),
        schema_version: None,
        checks: Vec::new(),
    };
    let mut client =
        postgres::Client::connect(&target.target, postgres::NoTls).map_err(|error| {
            EvalError::custom(format!(
                "connection-failed: {path}: postgres {} : {}",
                identity,
                sanitize_db_error(&error.to_string(), &target.target)
            ))
        })?;
    // 只读事务：check 对外部数据零写入；只写 SELECT。
    client
        .simple_query("BEGIN TRANSACTION READ ONLY")
        .map_err(|error| {
            EvalError::custom(format!(
                "connection-failed: {path}: postgres {}: {}",
                identity,
                sanitize_db_error(&error.to_string(), &target.target)
            ))
        })?;

    // 兼容状态：schema 版本表。
    if let Some(version) = &plan.version {
        let sql = format!(
            "SELECT \"{}\" FROM \"{}\" LIMIT 1",
            version.column, version.table
        );
        let rows = client.query(&sql, &[]).map_err(|error| {
            let text = sanitize_db_error(&error.to_string(), &target.target);
            if text.contains("does not exist") {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: version table {} missing: {text}",
                    version.table
                ))
            } else {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: version check failed: {text}"
                ))
            }
        })?;
        let observed: String = match rows.first() {
            Some(row) => {
                let value: Option<String> = row.get(0);
                value.unwrap_or_default()
            }
            None => {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: no version row in {}",
                    version.table
                )));
            }
        };
        if observed != version.expected {
            return Err(EvalError::custom(format!(
                "schema-incompatible: {path}: schema version {observed:?} in {}.{}, contract requires {:?}",
                version.table, version.column, version.expected
            )));
        }
        state.schema_version = Some(observed.clone());
        state.checks.push(CheckOutcome {
            category: "compatibility",
            name: "schema-version".to_string(),
            detail: format!("{}={observed} observed", version.column),
        });
    }
    // 兼容状态：必需表（information_schema，只读元数据）。
    for table in &plan.tables {
        let rows = client
            .query(
                "SELECT 1 FROM information_schema.tables WHERE table_schema = 'public' AND table_name = $1",
                &[&table],
            )
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: required table check: {}",
                    sanitize_db_error(&error.to_string(), &target.target)
                ))
            })?;
        if rows.is_empty() {
            return Err(EvalError::custom(format!(
                "schema-incompatible: {path}: required table {table:?} missing"
            )));
        }
        state.checks.push(CheckOutcome {
            category: "compatibility",
            name: format!("table {table}"),
            detail: "present".to_string(),
        });
    }
    // 兼容状态：必需列。
    for (table, required) in &plan.columns {
        let rows = client
            .query(
                "SELECT column_name FROM information_schema.columns WHERE table_schema = 'public' AND table_name = $1",
                &[&table],
            )
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: columns of {table:?}: {}",
                    sanitize_db_error(&error.to_string(), &target.target)
                ))
            })?;
        if rows.is_empty() {
            return Err(EvalError::custom(format!(
                "schema-incompatible: {path}: required table {table:?} missing"
            )));
        }
        let observed: Vec<String> = rows
            .iter()
            .map(|row| {
                let value: Option<String> = row.get(0);
                value.unwrap_or_default()
            })
            .collect();
        for column in required {
            if !observed.iter().any(|present| present == column) {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: required column {column:?} missing from table {table:?}"
                )));
            }
        }
        state.checks.push(CheckOutcome {
            category: "compatibility",
            name: format!("columns of {table}"),
            detail: format!("{} columns observed", observed.len()),
        });
    }
    // 兼容状态：必需扩展（pg_extension）。
    if !plan.extensions.is_empty() {
        let mut installed = Vec::new();
        let rows = client
            .query("SELECT extname FROM pg_extension", &[])
            .map_err(|error| {
                EvalError::custom(format!(
                    "schema-incompatible: {path}: extension check: {}",
                    sanitize_db_error(&error.to_string(), &target.target)
                ))
            })?;
        for row in rows.iter() {
            let name: String = row.get(0);
            installed.push(name);
        }
        for extension in &plan.extensions {
            if !installed.iter().any(|present| present == extension) {
                return Err(EvalError::custom(format!(
                    "schema-incompatible: {path}: required extension {extension:?} not installed"
                )));
            }
            state.checks.push(CheckOutcome {
                category: "compatibility",
                name: format!("extension {extension}"),
                detail: "installed".to_string(),
            });
        }
    }
    // 业务前置：数据集。
    for dataset in &plan.datasets {
        match &dataset.kind {
            DatasetKind::Rows(expected) => {
                let sql = format!("SELECT COUNT(*) FROM \"{}\"", dataset.name);
                let rows = client.query(&sql, &[]).map_err(|error| {
                    let text = sanitize_db_error(&error.to_string(), &target.target);
                    if text.contains("does not exist") {
                        EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: table missing",
                            dataset.name
                        ))
                    } else {
                        EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: {text}",
                            dataset.name
                        ))
                    }
                })?;
                let observed: i64 = match rows.first() {
                    Some(row) => {
                        let value: Option<i64> = row.get(0);
                        value.unwrap_or(0)
                    }
                    None => 0,
                };
                if observed != *expected {
                    return Err(EvalError::custom(format!(
                        "missing-dataset: {path}: dataset {:?}: {} rows observed, contract requires {}",
                        dataset.name, observed, expected
                    )));
                }
                state.checks.push(CheckOutcome {
                    category: "business",
                    name: format!("dataset {}", dataset.name),
                    detail: format!("{observed} rows"),
                });
            }
            DatasetKind::Marker { column, value } => {
                let sql = format!(
                    "SELECT 1 FROM \"{}\" WHERE \"{}\" = $1 LIMIT 1",
                    dataset.name, column
                );
                let rows = client.query(&sql, &[&value]).map_err(|error| {
                    let text = sanitize_db_error(&error.to_string(), &target.target);
                    if text.contains("does not exist") {
                        EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: table missing",
                            dataset.name
                        ))
                    } else {
                        EvalError::custom(format!(
                            "missing-dataset: {path}: dataset {:?}: {text}",
                            dataset.name
                        ))
                    }
                })?;
                if rows.is_empty() {
                    return Err(EvalError::custom(format!(
                        "missing-dataset: {path}: dataset {:?}: marker row ({} = ?) not found",
                        dataset.name, column
                    )));
                }
                state.checks.push(CheckOutcome {
                    category: "business",
                    name: format!("dataset {}", dataset.name),
                    detail: format!("marker {column} present"),
                });
            }
        }
    }
    // 精确快照：PostgreSQL 的制品恢复是显式 prepare 动作；check 如实
    // 报告已声明、未校验，不伪造比对结果。
    if plan.snapshot_sha256.is_some() {
        state.checks.push(CheckOutcome {
            category: "snapshot",
            name: "sha256".to_string(),
            detail: "declared in contract; artifact restore happens at prepare, not checked here"
                .to_string(),
        });
    }
    // 结束只读事务并显式断开（关闭路径可观察：失败类型化）。
    if let Err(error) = client.simple_query("ROLLBACK") {
        return Err(EvalError::custom(format!(
            "backend-failed: {path}: rollback: {}",
            sanitize_db_error(&error.to_string(), &target.target)
        )));
    }
    // 显式断开；close 的错误（罕见）与连接错误同族处理没有意义——
    // 事务已回滚、检查已完成，此处 best-effort 并留痕给上层 Drop。
    let _ = client.close();
    Ok(state)
}

/// 对一个数据库目标执行三类状态检查（只读）。任何一类不满足都以对应
/// 类型化错误返回：connection-failed / schema-incompatible /
/// missing-dataset / snapshot-mismatch。
pub fn check_database(
    target: &DatabaseTarget,
    entry: &ExternalEntry,
    what: &str,
) -> Result<DatabaseState, EvalError> {
    let plan = DatabasePlan::parse(entry, what)?;
    match target.driver {
        DatabaseDriver::Sqlite => check_sqlite(target, &plan, what),
        DatabaseDriver::Postgres => check_postgres(target, &plan, what),
    }
}
