//! Filesystem native-preview IPC for structured file formats rendered in the
//! original-type view.

use std::sync::Arc;

use crate::host::State;

use crate::core::common::ids::{ImageId, NodeId, NodeRef};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree;
use crate::core::filesystem::volumes::ntfs::{parse_ntfs_ads_id, parse_ntfs_id, NtfsSource};
use crate::core::preview::mft_preview::{
    self, build_ntfs_record_forensic_view, MftDigest, MftPage, MftRecordDetail, MftSessionCache,
    NtfsRecordForensicView,
};
use crate::core::preview::realm_preview::{self, RealmDigest, RealmRows};
use crate::core::preview::sqlite::sqlite_preview::{
    self, SqliteDigest, SqliteKey, SqliteQueryPage, SqliteRows, SqliteSearchResult,
};
use crate::core::preview::sqlite::sqlite_recovery::{self, SqliteRecovery};
use crate::core::preview::vim_swap::{self, VimSwapDigest};
use crate::state::AppState;
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_sqlite_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    key: Option<SqliteKey>,
) -> Result<SqliteDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || -> Result<SqliteDigest, AppError> {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )
        .map_err(AppError::from)?;
        sqlite_preview::preview_session(&session, &key).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_preview", err))?
}

/// Recover deleted records from a SQLite database (and its `-wal` or
/// `-journal`). `key` is the key the browser decrypted an encrypted database
/// with; the pages are decrypted again for carving.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_sqlite_deleted_records(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    key: Option<SqliteKey>,
) -> Result<SqliteRecovery, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        sqlite_recovery::recover(&image, &node_id, parent_id.as_deref(), &key)
            .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_deleted_records", err))?
}

/// One page of a single SQLite table's rows, with optional column sort.
/// Reuses the preview VFS session cached by `fs_sqlite_preview` (or imports it
/// on first call). `order_by` is validated against the table's real columns
/// server-side before it touches SQL. `key` decrypts an encrypted (SQLCipher)
/// database.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_sqlite_table_rows(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    table: String,
    offset: i64,
    limit: i64,
    order_by: Option<String>,
    descending: bool,
    key: Option<SqliteKey>,
) -> Result<SqliteRows, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || -> Result<SqliteRows, AppError> {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )
        .map_err(AppError::from)?;
        sqlite_preview::table_rows_for_session(
            &session,
            &key,
            &table,
            offset,
            limit,
            order_by.as_deref(),
            descending,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_table_rows", err))?
}

/// Execute one bounded SELECT against the database in the preview VFS.
/// 连接建立时已注册取证函数 `LC_UNIX`/`LC_UNIX_MS`/`LC_WEBKIT`/`LC_COCOA`/
/// `LC_FILETIME`/`LC_PROTO`，SQL 内可直接调用。
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_sqlite_query(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    sql: String,
    parameters: Option<Vec<serde_json::Value>>,
    offset: u32,
    limit: u32,
    key: Option<SqliteKey>,
) -> Result<SqliteQueryPage, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    tokio::task::spawn_blocking(move || {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )?;
        sqlite_preview::query_session(
            &session,
            &key.unwrap_or_default(),
            &sql,
            parameters.as_deref().unwrap_or_default(),
            offset,
            limit,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_query", err))?
}

/// Search across all tables in a SQLite database by substring or regex.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_sqlite_search(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    pattern: String,
    is_regex: Option<bool>,
    limit: Option<usize>,
    key: Option<SqliteKey>,
) -> Result<SqliteSearchResult, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    let key = key.unwrap_or_default();
    let is_regex = is_regex.unwrap_or(false);
    let limit = limit.unwrap_or(200);
    tokio::task::spawn_blocking(move || -> Result<SqliteSearchResult, AppError> {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )
        .map_err(AppError::from)?;
        sqlite_preview::search_for_session(&session, &key, &pattern, is_regex, limit)
            .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_search", err))?
}

/// Realm needs random access to the whole file. A prefix could make pages omitted by the read limit
/// look like actual corruption. A 256 MiB limit covers typical mobile app databases while bounding
/// memory in the native preview.
const REALM_READ_CAP: usize = 256 * 1024 * 1024;

fn realm_bytes_cached(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<crate::state::RealmBytesCache>,
    image_id: &str,
    node_id: &str,
) -> Result<(Arc<[u8]>, u64), AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return Ok((entry.bytes.clone(), entry.file_size));
        }
    }

    let mut session = fs_tree::FsSession::new(image);
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    if stat.size > REALM_READ_CAP as u64 {
        return Err(AppError::resource_limit(format!(
            "Realm 文件大于 {} MiB 原类型预览上限；为避免误读半截数据库，请导出后用专用工具查看。",
            REALM_READ_CAP / (1024 * 1024)
        )));
    }

    let data = session
        .read_file_limited(node_id, REALM_READ_CAP)
        .map_err(AppError::from)?;
    let bytes: Arc<[u8]> = Arc::from(data.into_boxed_slice());
    *cache = Some(crate::state::RealmBytesCache {
        key,
        bytes: bytes.clone(),
        file_size: stat.size,
    });
    Ok((bytes, stat.size))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_realm_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<RealmDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.realm_session.clone();
    tokio::task::spawn_blocking(move || -> Result<RealmDigest, AppError> {
        let (bytes, file_size) = {
            let mut guard = cache.blocking_lock();
            realm_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        realm_preview::preview(bytes, file_size, false).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_realm_preview", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_realm_table_rows(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    table_number: usize,
    offset: usize,
    limit: usize,
) -> Result<RealmRows, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.realm_session.clone();
    tokio::task::spawn_blocking(move || -> Result<RealmRows, AppError> {
        let (bytes, _file_size) = {
            let mut guard = cache.blocking_lock();
            realm_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        realm_preview::table_rows(bytes, table_number, offset, limit).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_realm_table_rows", err))?
}

/// Read limit for binary structure parsing. Headers, imports, exports, and version resources are
/// near the start, but section entropy needs section bytes. Read up to 64 MiB and mark larger files
/// as truncated.
const BINARY_READ_CAP: usize = 64 * 1024 * 1024;

/// Parse an evidence file as ELF, Mach-O, PE, or Unix ar by magic bytes for the native preview.
/// Return an explanatory error if the node is not a supported binary.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_binary_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::binary::binfmt::NativeReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::binary::binfmt::NativeReport, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, BINARY_READ_CAP)
                .map_err(AppError::from)?;
            crate::core::preview::binary::binfmt::parse(&data, stat.size.max(data.len() as u64))
                .map_err(AppError::from)
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_binary_preview", err))?
}

/// Read limit for GGUF. The header, metadata, and tensor descriptors are near the start.
/// Vocabularies with hundreds of thousands of tokens typically occupy only a few MiB, and the
/// preview does not read tensor weights. A 64 MiB window leaves ample room.
const GGUF_READ_CAP: usize = 64 * 1024 * 1024;

/// Parse the evidence file's GGUF structure for the native preview. Return an explanatory error for
/// another format.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_gguf_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::gguf::GgufReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::gguf::GgufReport, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, GGUF_READ_CAP)
                .map_err(AppError::from)?;
            crate::core::preview::gguf::parse(&data, stat.size.max(data.len() as u64))
                .map_err(AppError::from)
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_gguf_preview", err))?
}

/// Read the entire property list. A binary plist's offset table and trailer are at the end.
const PLIST_READ_CAP: usize = 64 * 1024 * 1024;

/// ZIP structure read limit. The central directory is at the end, and the file-node read primitive
/// here cannot seek to an offset, so load the archive to locate it. The 128 MiB whole-file limit
/// covers typical forensic archives. A truncated read that cannot reach the central directory
/// returns an error. Member previews reuse the same bytes in `AppState::zip_session`.
const ZIP_READ_CAP: usize = 128 * 1024 * 1024;

/// Per-member decompression limit. A 1 MiB prefix is enough for a text or hex preview and avoids
/// inflating multi-GiB entries into memory.
const ZIP_MEMBER_READ_CAP: usize = 1024 * 1024;

/// Get or populate the single-entry cache of archive bytes for a ZIP node. Return the bytes and a
/// flag indicating truncation at the read limit. Call only within `spawn_blocking` while holding
/// the `zip_session` lock.
fn zip_bytes_cached(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<crate::state::ZipBytesCache>,
    image_id: &str,
    node_id: &str,
) -> Result<(Arc<Vec<u8>>, bool), AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return Ok((entry.bytes.clone(), entry.truncated));
        }
    }
    let mut session = fs_tree::FsSession::new(image);
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    let data = session
        .read_file_limited(node_id, ZIP_READ_CAP)
        .map_err(AppError::from)?;
    let truncated = stat.size > data.len() as u64;
    let bytes = Arc::new(data);
    *cache = Some(crate::state::ZipBytesCache {
        key,
        bytes: bytes.clone(),
        truncated,
    });
    Ok((bytes, truncated))
}

/// Read the ZIP central directory for the native-preview file tree. Return an explanatory error if
/// the node is not a valid ZIP archive.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_zip_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::zip_preview::ZipPreview, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.zip_session.clone();
    tokio::task::spawn_blocking(move || -> Result<crate::core::preview::zip_preview::ZipPreview, AppError> {
        // Hold the lock only while getting the bytes, so parsing does not block another preview.
        let (bytes, truncated) = {
            let mut guard = cache.blocking_lock();
            zip_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        match crate::core::preview::zip_preview::parse(&bytes, bytes.len() as u64, truncated) {
            Ok(report) => Ok(report),
            Err(err) if truncated => {
                tracing::warn!("fs_zip_preview truncated parse failed: {err:#}");
                Err(AppError::resource_limit(format!(
                    "压缩包大于 {} MiB 结构解析上限，尾部中央目录不可达，无法读取内部结构；请导出该文件后查看。",
                    ZIP_READ_CAP / (1024 * 1024)
                )))
            }
            Err(err) => Err(AppError::from(err)),
        }
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_zip_preview", err))?
}

/// Decompress up to 1 MiB from a ZIP member for its text or hex preview. Return the raw bytes
/// through `crate::host::Response` as an ArrayBuffer rather than a JSON integer array. Return an
/// explanatory error for directories, symlinks, encrypted members, and unsupported compression
/// methods.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_zip_member_read(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    member_path: String,
    max_bytes: usize,
) -> Result<crate::host::Response, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.zip_session.clone();
    let data = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AppError> {
        let (bytes, _truncated) = {
            let mut guard = cache.blocking_lock();
            zip_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        crate::core::preview::zip_preview::read_member(
            &bytes,
            &member_path,
            max_bytes.min(ZIP_MEMBER_READ_CAP),
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_zip_member_read", err))??;
    Ok(crate::host::Response::new(data))
}

/// Read limit for CSV and TSV. The table view keeps parsed rows in memory for sorting and
/// statistics, so cap the input at 16 MiB and mark larger files as truncated. `csv_table::MAX_ROWS`
/// caps the result rows separately.
const CSV_READ_CAP: usize = 16 * 1024 * 1024;

/// Parse CSV or TSV in evidence for the native-preview table. Detect the delimiter when `delimiter`
/// is None, empty, or "auto". Otherwise use the supplied delimiter. The frontend calls again when
/// the delimiter changes and owns rendering, search, and sorting.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_csv_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    delimiter: Option<String>,
) -> Result<crate::core::preview::tables::csv_table::CsvTable, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::tables::csv_table::CsvTable, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, CSV_READ_CAP)
                .map_err(AppError::from)?;
            let truncated_bytes = stat.size > data.len() as u64;
            let delim =
                crate::core::preview::tables::csv_table::delimiter_from_str(delimiter.as_deref());
            Ok(crate::core::preview::tables::csv_table::parse(
                &data,
                delim,
                truncated_bytes,
            ))
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_csv_preview", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_vim_swap_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<VimSwapDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(move || {
        vim_swap::preview_vim_swap(&image, &node_id).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_vim_swap_preview", err))?
}

const REGISTRY_SIDECAR_CAP: usize = 128 * 1024 * 1024;

fn infer_ntfs_parent_id(image: &Arc<EvidenceSession>, node_id: &str) -> Option<String> {
    let (source, record) = parse_ntfs_id(node_id)?;
    let vol = fs_tree::open_ntfs_for_source(image, source).ok()?;
    let meta = vol.record_metadata(record).ok()?;
    let parent_record = meta
        .filenames
        .iter()
        .max_by_key(|f| mft_preview::namespace_priority(f.namespace))
        .map(|f| f.parent_record)?;
    Some(match source {
        NtfsSource::Partition(p) => {
            if parent_record == 5 {
                format!("part:{p}")
            } else {
                format!("ntfs:part:{p}:{parent_record}")
            }
        }
        NtfsSource::Lvm { part_id, lv_index } => {
            if parent_record == 5 {
                format!("lvm:{part_id}:{lv_index}")
            } else {
                format!("ntfs:lvm:{part_id}:{lv_index}:{parent_record}")
            }
        }
    })
}

fn find_registry_sidecars(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    parent_id: Option<&str>,
) -> (String, Vec<(String, Vec<u8>)>) {
    let parent = match parent_id {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => infer_ntfs_parent_id(image, node_id).unwrap_or_else(|| {
            let trimmed = node_id.trim_end_matches('/');
            trimmed
                .rfind('/')
                .map(|idx| trimmed[..idx].to_string())
                .unwrap_or_default()
        }),
    };
    let Ok(siblings) = fs_tree::children_for_image(image, &parent) else {
        return (String::new(), Vec::new());
    };
    let Some(target) = siblings.iter().find(|s| s.id == node_id) else {
        return (String::new(), Vec::new());
    };
    let target_name = target.name.clone();
    let mut session = fs_tree::FsSession::new(image);

    let mut load_suffix = |suffix: &str| -> Option<(String, Vec<u8>)> {
        let wanted = format!("{target_name}{suffix}");
        let node = siblings.iter().find(|s| {
            s.kind == fs_tree::NodeKind::File && s.name.eq_ignore_ascii_case(&wanted) && s.size > 0
        })?;
        let bytes = session
            .read_file_limited(&node.id, REGISTRY_SIDECAR_CAP)
            .ok()?;
        (!bytes.is_empty()).then(|| (node.name.clone(), bytes))
    };

    let mut sidecars = Vec::new();
    for suffix in [".LOG1", ".LOG2"] {
        if let Some(item) = load_suffix(suffix) {
            sidecars.push(item);
        }
    }
    if sidecars.is_empty() {
        if let Some(item) = load_suffix(".LOG") {
            sidecars.push(item);
        }
    }
    (target_name, sidecars)
}

fn ensure_mft_cached<'a>(
    session: &mut fs_tree::FsSession<'_>,
    cache: &'a mut Option<MftSessionCache>,
    image_id: &str,
    node_id: &str,
) -> Result<&'a mut MftSessionCache, AppError> {
    let key = format!("{image_id}\u{1f}{node_id}");
    let hit = cache.as_ref().is_some_and(|entry| entry.key == key);
    if !hit {
        let stat = session.file_stat(node_id).map_err(AppError::from)?;
        let (record_size, total_records, digest) =
            mft_preview::open_mft_digest(session, node_id, stat.size)
                .map_err(|e| AppError::internal(e.to_string()))?;
        *cache = Some(MftSessionCache {
            key,
            node_id: node_id.to_string(),
            file_size: stat.size,
            record_size,
            total_records,
            digest,
            parent_cache: std::collections::HashMap::new(),
            full_index: None,
        });
    }
    cache
        .as_mut()
        .ok_or_else(|| AppError::internal("mft cache not initialized"))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_mft_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<MftDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.mft_session.clone();
    tokio::task::spawn_blocking(move || -> Result<MftDigest, AppError> {
        let mut session = fs_tree::FsSession::new(&image);
        let mut guard = cache.blocking_lock();
        let entry = ensure_mft_cached(&mut session, &mut guard, &image_id, &node_id)?;
        Ok(entry.digest.clone())
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_mft_preview", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_mft_records(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    query: Option<String>,
    filter: Option<String>,
    offset: usize,
    limit: usize,
) -> Result<MftPage, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.mft_session.clone();
    tokio::task::spawn_blocking(move || -> Result<MftPage, AppError> {
        let mut session = fs_tree::FsSession::new(&image);
        let mut guard = cache.blocking_lock();
        let entry = ensure_mft_cached(&mut session, &mut guard, &image_id, &node_id)?;
        mft_preview::list_mft_records(
            &mut session,
            entry,
            query.as_deref(),
            filter.as_deref(),
            offset,
            limit.clamp(1, 500),
        )
        .map_err(|e| AppError::internal(e.to_string()))
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_mft_records", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_mft_record_detail(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    record_number: u64,
) -> Result<MftRecordDetail, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.mft_session.clone();
    tokio::task::spawn_blocking(move || -> Result<MftRecordDetail, AppError> {
        let mut session = fs_tree::FsSession::new(&image);
        let mut guard = cache.blocking_lock();
        let entry = ensure_mft_cached(&mut session, &mut guard, &image_id, &node_id)?;
        mft_preview::read_mft_record_detail(&mut session, entry, record_number)
            .map_err(|e| AppError::internal(e.to_string()))
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_mft_record_detail", err))?
}

/// Inspect raw NTFS `$STANDARD_INFORMATION` (`$SI`) and `$FILE_NAME` (`$FN`) metadata for any
/// `ntfs:...` or `ntfs-ads:...` file node; returns `None` for non-NTFS nodes or index-only sessions.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_ntfs_record_metadata(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<Option<NtfsRecordForensicView>, AppError> {
    let parsed = parse_ntfs_id(&node_id)
        .or_else(|| parse_ntfs_ads_id(&node_id).map(|(src, rec, _)| (src, rec)));
    let Some((source, record)) = parsed else {
        return Ok(None);
    };
    let image = loaded_image_app_error(&state, &image_id).await?;
    if image.is_index_only() {
        return Ok(None);
    }
    tokio::task::spawn_blocking(
        move || -> Result<Option<NtfsRecordForensicView>, AppError> {
            let volume =
                fs_tree::open_ntfs_for_source(&image, source).map_err(AppError::from)?;
            let raw = volume
                .record_metadata(record)
                .map_err(AppError::from)?;
            Ok(Some(build_ntfs_record_forensic_view(&raw)))
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_ntfs_record_metadata", err))?
}

/// Inspect a PostgreSQL `PGDATA` directory or standalone 8 KiB heap table file.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_pgdata_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
) -> Result<crate::core::preview::pgdata::PgDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let parent_id = parent_id
        .map(|id| id.to_string())
        .or_else(|| infer_ntfs_parent_id(&image, &node_id));
    tokio::task::spawn_blocking(move || {
        crate::core::preview::pgdata::preview_pgdata(&image, &node_id, parent_id.as_deref())
            .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_pgdata_preview", err))?
}

/// Read rows (including dead/deleted tuples when `include_dead` is true) from a PostgreSQL table.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_pgdata_rows(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    table_node_id: Option<NodeId>,
    include_dead: Option<bool>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<crate::core::preview::pgdata::PgTableRows, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let parent_id = parent_id
        .map(|id| id.to_string())
        .or_else(|| infer_ntfs_parent_id(&image, &node_id));
    let include_dead = include_dead.unwrap_or(true);
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(200);
    tokio::task::spawn_blocking(move || {
        crate::core::preview::pgdata::read_pgdata_table_rows(
            &image,
            &node_id,
            parent_id.as_deref(),
            table_node_id.as_deref(),
            include_dead,
            offset,
            limit,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_pgdata_rows", err))?
}

/// Parse a LevelDB / Chromium IndexedDB directory or `.ldb`/`.sst`/`.log` file.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_leveldb_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    query: Option<String>,
    include_deleted: Option<bool>,
    limit: Option<usize>,
) -> Result<crate::core::preview::leveldb::LevelDbDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let parent_id = parent_id
        .map(|id| id.to_string())
        .or_else(|| infer_ntfs_parent_id(&image, &node_id));
    let include_deleted = include_deleted.unwrap_or(true);
    let limit = limit.unwrap_or(300);
    tokio::task::spawn_blocking(move || {
        crate::core::preview::leveldb::preview_leveldb(
            &image,
            &node_id,
            parent_id.as_deref(),
            query.as_deref(),
            include_deleted,
            limit,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_leveldb_preview", err))?
}

/// Parse a binary `systemd-journal` (`.journal`, magic `LPKSHHRH`) file.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_journal_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    query: Option<String>,
    priority_max: Option<u8>,
    limit: Option<usize>,
) -> Result<crate::core::preview::journal::JournalDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let limit = limit.unwrap_or(300);
    tokio::task::spawn_blocking(move || {
        crate::core::preview::journal::preview_systemd_journal(
            &image,
            &node_id,
            query.as_deref(),
            priority_max,
            limit,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_journal_preview", err))?
}
