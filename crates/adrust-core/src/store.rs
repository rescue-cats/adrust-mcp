use crate::config::ResolvedProject;
use crate::embeddings::{
    EmbeddingClient, chunk_adr, cosine_similarity, decode_f32_le, encode_f32_le, rrf_fuse,
};
use crate::error::AdrError;
use crate::graph::AdrGraph;
use crate::model::{AdrDocument, AdrId, AdrStatus, LoadedProjectAdrs};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStats {
    pub total_adrs: usize,
    pub updated_adrs: usize,
    pub removed_adrs: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedSyncStats {
    pub model: String,
    pub chunks_embedded: usize,
    pub chunks_cached: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchFilter {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub status: Option<AdrStatus>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub decider: Option<String>,
    #[serde(default)]
    pub date_from: Option<String>,
    #[serde(default)]
    pub date_to: Option<String>,
    #[serde(default)]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_search_limit() -> usize {
    20
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub project: String,
    pub id: String,
    pub title: String,
    pub status: AdrStatus,
    pub date: String,
    pub tags: Vec<String>,
    pub path: PathBuf,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub mode: String,
    pub warnings: Vec<String>,
    pub hits: Vec<SearchHit>,
}

/// Per-project SQLite cache storing parsed ADR metadata, FTS5 full-text index,
/// graph edges, and opt-in `f32` embedding blobs (ADR-0004).
pub struct ProjectStore {
    conn: Connection,
}

impl ProjectStore {
    pub fn open(db_path: &Path) -> Result<ProjectStore, AdrError> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;
        }
        let conn = Connection::open(db_path)?;
        let store = ProjectStore { conn };
        store.init_schema()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<ProjectStore, AdrError> {
        let conn = Connection::open_in_memory()?;
        let store = ProjectStore { conn };
        store.init_schema()?;
        Ok(store)
    }

    pub fn rebuild(
        project: &ResolvedProject,
        loaded: &LoadedProjectAdrs,
    ) -> Result<SyncStats, AdrError> {
        if project.cache_db_path.exists() {
            fs::remove_file(&project.cache_db_path)
                .map_err(|e| AdrError::io_with_path(project.cache_db_path.clone(), e))?;
        }
        let mut store = ProjectStore::open(&project.cache_db_path)?;
        store.sync_project(project, loaded)
    }

    fn init_schema(&self) -> Result<(), AdrError> {
        self.conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS adrs (
                id TEXT PRIMARY KEY,
                number INTEGER NOT NULL,
                filename TEXT NOT NULL,
                path TEXT NOT NULL,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                date TEXT NOT NULL,
                updated TEXT,
                deciders_json TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                body TEXT NOT NULL,
                raw_content TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS adrs_fts USING fts5(
                id UNINDEXED,
                title,
                tags,
                deciders,
                body,
                tokenize='porter unicode61'
            );

            CREATE TABLE IF NOT EXISTS edges (
                from_id TEXT NOT NULL,
                to_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                PRIMARY KEY (from_id, to_id, kind)
            );

            CREATE TABLE IF NOT EXISTS chunks (
                adr_id TEXT NOT NULL,
                section TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                model TEXT NOT NULL,
                dims INTEGER NOT NULL,
                content TEXT NOT NULL,
                vector BLOB NOT NULL,
                PRIMARY KEY (adr_id, section)
            );
            "#,
        )?;
        Ok(())
    }

    /// Incrementally synchronize parsed ADRs into SQLite keyed by SHA-256 content hash.
    pub fn sync_project(
        &mut self,
        project: &ResolvedProject,
        loaded: &LoadedProjectAdrs,
    ) -> Result<SyncStats, AdrError> {
        let mut existing_hashes: BTreeMap<String, String> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare("SELECT id, content_hash FROM adrs")?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let hash: String = row.get(1)?;
                Ok((id, hash))
            })?;
            for row in rows {
                let (id, hash) = row?;
                existing_hashes.insert(id, hash);
            }
        }

        let current_ids: BTreeSet<String> = loaded
            .documents
            .iter()
            .map(|d| d.frontmatter.id.clone())
            .collect();

        let tx = self.conn.transaction()?;
        let mut removed_adrs = 0usize;
        for old_id in existing_hashes.keys() {
            if !current_ids.contains(old_id) {
                tx.execute("DELETE FROM adrs WHERE id = ?1", params![old_id])?;
                tx.execute("DELETE FROM adrs_fts WHERE id = ?1", params![old_id])?;
                tx.execute("DELETE FROM edges WHERE from_id = ?1", params![old_id])?;
                tx.execute("DELETE FROM chunks WHERE adr_id = ?1", params![old_id])?;
                removed_adrs += 1;
            }
        }

        let mut updated_adrs = 0usize;
        for doc in &loaded.documents {
            let id = &doc.frontmatter.id;
            let unchanged = existing_hashes
                .get(id)
                .map(|h| h == &doc.content_hash)
                .unwrap_or(false);
            if unchanged {
                continue;
            }

            let number = AdrId::parse(
                id,
                &project.config.naming.id_prefix,
                project.config.naming.id_padding,
            )
            .map(|parsed| parsed.number)
            .unwrap_or(0);
            let deciders_json = serde_json::to_string(&doc.frontmatter.deciders)?;
            let tags_json = serde_json::to_string(&doc.frontmatter.tags)?;

            tx.execute(
                r#"
                INSERT INTO adrs (
                    id, number, filename, path, title, status, date, updated,
                    deciders_json, tags_json, content_hash, body, raw_content
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                ON CONFLICT(id) DO UPDATE SET
                    number = excluded.number,
                    filename = excluded.filename,
                    path = excluded.path,
                    title = excluded.title,
                    status = excluded.status,
                    date = excluded.date,
                    updated = excluded.updated,
                    deciders_json = excluded.deciders_json,
                    tags_json = excluded.tags_json,
                    content_hash = excluded.content_hash,
                    body = excluded.body,
                    raw_content = excluded.raw_content
                "#,
                params![
                    id,
                    number as i64,
                    doc.filename,
                    doc.path.to_string_lossy().to_string(),
                    doc.frontmatter.title,
                    doc.frontmatter.status.as_str(),
                    doc.frontmatter.date,
                    doc.frontmatter.updated,
                    deciders_json,
                    tags_json,
                    doc.content_hash,
                    doc.body,
                    doc.raw_content,
                ],
            )?;

            tx.execute("DELETE FROM adrs_fts WHERE id = ?1", params![id])?;
            tx.execute(
                "INSERT INTO adrs_fts (id, title, tags, deciders, body) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    doc.frontmatter.title,
                    doc.frontmatter.tags.join(" "),
                    doc.frontmatter.deciders.join(" "),
                    doc.body,
                ],
            )?;

            // Stale embeddings for modified ADRs are invalidated so they will be re-embedded on demand.
            tx.execute(
                "DELETE FROM chunks WHERE adr_id = ?1 AND content_hash != ?2",
                params![id, doc.content_hash],
            )?;
            updated_adrs += 1;
        }

        // Refresh edge table whenever anything changed (or if empty).
        if updated_adrs > 0 || removed_adrs > 0 {
            tx.execute("DELETE FROM edges", [])?;
            let graph = AdrGraph::build(&project.name, &loaded.documents);
            for edge in graph.edges() {
                tx.execute(
                    "INSERT OR IGNORE INTO edges (from_id, to_id, kind) VALUES (?1, ?2, ?3)",
                    params![edge.from, edge.to, edge.kind.label()],
                )?;
            }
        }

        tx.commit()?;

        Ok(SyncStats {
            total_adrs: loaded.documents.len(),
            updated_adrs,
            removed_adrs,
        })
    }

    pub fn max_adr_number(&self) -> Result<Option<u32>, AdrError> {
        let val: Option<i64> = self
            .conn
            .query_row("SELECT MAX(number) FROM adrs", [], |row| row.get(0))?;
        Ok(val.map(|v| v.max(0) as u32))
    }

    /// Search offline using SQLite FTS5 BM25 + structured metadata filters.
    pub fn search_fts(
        &self,
        project_name: &str,
        filter: &SearchFilter,
    ) -> Result<SearchResponse, AdrError> {
        self.search_hybrid(project_name, filter, None, "", Vec::new())
    }

    /// Search using FTS5 BM25 + structured filters, optionally fused with pure-Rust cosine
    /// similarity over stored `f32` embedding blobs via Reciprocal Rank Fusion (RRF).
    pub fn search_hybrid(
        &self,
        project_name: &str,
        filter: &SearchFilter,
        query_embedding: Option<&[f32]>,
        embedding_model: &str,
        warnings: Vec<String>,
    ) -> Result<SearchResponse, AdrError> {
        let limit = if filter.limit == 0 { 20 } else { filter.limit };
        let allowed_ids = self.filter_matching_ids(filter)?;
        if allowed_ids.is_empty() {
            return Ok(SearchResponse {
                mode: "filtered".to_string(),
                warnings,
                hits: Vec::new(),
            });
        }

        let query_text = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());

        let Some(query_str) = query_text else {
            // Pure structured metadata filter (no search terms).
            let mut hits = Vec::new();
            for id in allowed_ids.into_iter().take(limit) {
                if let Some(hit) = self.load_search_hit(project_name, &id, 1.0, None)? {
                    hits.push(hit);
                }
            }
            return Ok(SearchResponse {
                mode: "filtered".to_string(),
                warnings,
                hits,
            });
        };

        // 1. Run FTS5 BM25 ranked search.
        let fts_query = build_safe_fts_query(query_str);
        let mut fts_ranked: Vec<(String, f64, String)> = Vec::new();
        if !fts_query.is_empty() {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT id, bm25(adrs_fts) AS rank,
                       snippet(adrs_fts, 4, '[', ']', '...', 18) AS snip
                FROM adrs_fts
                WHERE adrs_fts MATCH ?1
                ORDER BY rank ASC
                LIMIT 200
                "#,
            )?;
            let rows = stmt.query_map(params![fts_query], |row| {
                let id: String = row.get(0)?;
                let rank: f64 = row.get(1)?;
                let snip: String = row.get(2)?;
                Ok((id, rank, snip))
            })?;
            for row in rows {
                let (id, rank, snip) = row?;
                if allowed_ids.contains(&id) {
                    fts_ranked.push((id, rank, snip));
                }
            }
        }

        // Fallback substring match on ID/title if FTS5 returned nothing (e.g., exact ID lookup).
        if fts_ranked.is_empty() {
            let needle = query_str.to_ascii_lowercase();
            let mut stmt = self
                .conn
                .prepare("SELECT id, title FROM adrs ORDER BY number ASC")?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let title: String = row.get(1)?;
                Ok((id, title))
            })?;
            for row in rows {
                let (id, title) = row?;
                if allowed_ids.contains(&id)
                    && (id.to_ascii_lowercase().contains(&needle)
                        || title.to_ascii_lowercase().contains(&needle))
                {
                    fts_ranked.push((id, 0.0, title));
                }
            }
        }

        let mut snippet_by_id: BTreeMap<String, String> = BTreeMap::new();
        let mut fts_ids: Vec<String> = Vec::new();
        for (id, _rank, snip) in &fts_ranked {
            snippet_by_id.insert(id.clone(), snip.clone());
            fts_ids.push(id.clone());
        }

        // 2. If query embedding is available, compute pure-Rust cosine similarity over SQLite blobs.
        let mut semantic_ids: Vec<String> = Vec::new();
        if let Some(q_vec) = query_embedding
            && !q_vec.is_empty()
        {
            let mut best_sim_by_adr: BTreeMap<String, f32> = BTreeMap::new();
            let mut stmt = self.conn.prepare(
                "SELECT adr_id, dims, vector FROM chunks WHERE model = ?1",
            )?;
            let rows = stmt.query_map(params![embedding_model], |row| {
                let adr_id: String = row.get(0)?;
                let dims: i64 = row.get(1)?;
                let blob: Vec<u8> = row.get(2)?;
                Ok((adr_id, dims, blob))
            })?;
            for row in rows {
                let (adr_id, dims, blob) = row?;
                if !allowed_ids.contains(&adr_id) || dims as usize != q_vec.len() {
                    continue;
                }
                let vec = decode_f32_le(&blob);
                let sim = cosine_similarity(q_vec, &vec);
                let entry = best_sim_by_adr.entry(adr_id).or_insert(f32::NEG_INFINITY);
                if sim > *entry {
                    *entry = sim;
                }
            }

            let mut sem_pairs: Vec<(String, f32)> = best_sim_by_adr.into_iter().collect();
            sem_pairs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            semantic_ids = sem_pairs.into_iter().map(|(id, _)| id).collect();
        }

        // 3. Fuse via RRF if semantic results exist; otherwise return FTS5 BM25 hits.
        let mut hits = Vec::new();
        if !semantic_ids.is_empty() {
            let fused = rrf_fuse(&fts_ids, &semantic_ids, 60.0);
            for item in fused.into_iter().take(limit) {
                let snip = snippet_by_id.get(&item.adr_id).cloned();
                if let Some(hit) =
                    self.load_search_hit(project_name, &item.adr_id, item.score, snip)?
                {
                    hits.push(hit);
                }
            }
            Ok(SearchResponse {
                mode: "hybrid_rrf".to_string(),
                warnings,
                hits,
            })
        } else {
            for (idx, (id, _bm25, snip)) in fts_ranked.into_iter().take(limit).enumerate() {
                let score = 1.0 / ((idx as f64) + 1.0);
                if let Some(hit) = self.load_search_hit(project_name, &id, score, Some(snip))? {
                    hits.push(hit);
                }
            }
            Ok(SearchResponse {
                mode: "fts5".to_string(),
                warnings,
                hits,
            })
        }
    }

    /// Synchronize embeddings for all stale or unembedded ADR chunks via HTTP endpoint.
    /// Never called by `lint` or `hook` commands (ADR-0004).
    pub async fn sync_embeddings(
        &mut self,
        project: &ResolvedProject,
        documents: &[AdrDocument],
    ) -> Result<EmbedSyncStats, AdrError> {
        if !project.config.embeddings.enabled {
            return Err(AdrError::Embedding(
                "embeddings are disabled in adrust.toml".to_string(),
            ));
        }

        let client = EmbeddingClient::from_config(&project.config.embeddings)?;
        let model = client.model().to_string();

        // Find already up-to-date (adr_id, section) chunks for this model + content_hash.
        let mut cached_keys: BTreeSet<(String, String)> = BTreeSet::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT adr_id, section, content_hash, model FROM chunks",
            )?;
            let rows = stmt.query_map([], |row| {
                let adr_id: String = row.get(0)?;
                let section: String = row.get(1)?;
                let hash: String = row.get(2)?;
                let row_model: String = row.get(3)?;
                Ok((adr_id, section, hash, row_model))
            })?;
            let hash_by_id: BTreeMap<&str, &str> = documents
                .iter()
                .map(|d| (d.frontmatter.id.as_str(), d.content_hash.as_str()))
                .collect();
            for row in rows {
                let (adr_id, section, hash, row_model) = row?;
                if row_model == model
                    && hash_by_id
                        .get(adr_id.as_str())
                        .map(|h| *h == hash.as_str())
                        .unwrap_or(false)
                {
                    cached_keys.insert((adr_id, section));
                }
            }
        }

        let mut pending: Vec<(String, String, String, String)> = Vec::new();
        let mut chunks_cached = 0usize;

        for doc in documents {
            for chunk in chunk_adr(doc) {
                if cached_keys.contains(&(chunk.adr_id.clone(), chunk.section.clone())) {
                    chunks_cached += 1;
                } else {
                    pending.push((
                        chunk.adr_id,
                        chunk.section,
                        doc.content_hash.clone(),
                        chunk.content,
                    ));
                }
            }
        }

        let mut chunks_embedded = 0usize;
        // Batch requests (up to 16 chunks per HTTP call).
        for batch in pending.chunks(16) {
            let texts: Vec<String> = batch.iter().map(|item| item.3.clone()).collect();
            let vectors = client.embed_texts(&texts).await?;

            let tx = self.conn.transaction()?;
            for (item, vec) in batch.iter().zip(vectors.iter()) {
                let blob = encode_f32_le(vec);
                tx.execute(
                    r#"
                    INSERT INTO chunks (adr_id, section, content_hash, model, dims, content, vector)
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                    ON CONFLICT(adr_id, section) DO UPDATE SET
                        content_hash = excluded.content_hash,
                        model = excluded.model,
                        dims = excluded.dims,
                        content = excluded.content,
                        vector = excluded.vector
                    "#,
                    params![
                        item.0,
                        item.1,
                        item.2,
                        model,
                        vec.len() as i64,
                        item.3,
                        blob,
                    ],
                )?;
                chunks_embedded += 1;
            }
            tx.commit()?;
        }

        Ok(EmbedSyncStats {
            model,
            chunks_embedded,
            chunks_cached,
        })
    }

    fn filter_matching_ids(&self, filter: &SearchFilter) -> Result<BTreeSet<String>, AdrError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, status, date, deciders_json, tags_json FROM adrs ORDER BY number ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let status: String = row.get(1)?;
            let date: String = row.get(2)?;
            let deciders_json: String = row.get(3)?;
            let tags_json: String = row.get(4)?;
            Ok((id, status, date, deciders_json, tags_json))
        })?;

        let mut supersedes_set: Option<BTreeSet<String>> = None;
        if let Some(target) = &filter.supersedes {
            let mut s = BTreeSet::new();
            let mut estmt = self.conn.prepare(
                "SELECT from_id FROM edges WHERE kind = 'supersedes' AND to_id = ?1",
            )?;
            let erows = estmt.query_map(params![target], |row| row.get::<_, String>(0))?;
            for r in erows {
                s.insert(r?);
            }
            supersedes_set = Some(s);
        }

        let mut superseded_by_set: Option<BTreeSet<String>> = None;
        if let Some(replacer) = &filter.superseded_by {
            let mut s = BTreeSet::new();
            let mut estmt = self.conn.prepare(
                "SELECT to_id FROM edges WHERE kind = 'supersedes' AND from_id = ?1",
            )?;
            let erows = estmt.query_map(params![replacer], |row| row.get::<_, String>(0))?;
            for r in erows {
                s.insert(r?);
            }
            superseded_by_set = Some(s);
        }

        let mut matched = BTreeSet::new();
        for row in rows {
            let (id, status_str, date, deciders_json, tags_json) = row?;

            if let Some(expected_status) = filter.status
                && status_str != expected_status.as_str()
            {
                continue;
            }
            if let Some(from_date) = &filter.date_from
                && date.as_str() < from_date.as_str()
            {
                continue;
            }
            if let Some(to_date) = &filter.date_to
                && date.as_str() > to_date.as_str()
            {
                continue;
            }
            if !filter.tags.is_empty() {
                let row_tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                let all_present = filter.tags.iter().all(|req_tag| {
                    row_tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(req_tag.as_str()))
                });
                if !all_present {
                    continue;
                }
            }
            if let Some(dec_filter) = &filter.decider {
                let row_deciders: Vec<String> =
                    serde_json::from_str(&deciders_json).unwrap_or_default();
                let needle = dec_filter.to_ascii_lowercase();
                if !row_deciders
                    .iter()
                    .any(|d| d.to_ascii_lowercase().contains(&needle))
                {
                    continue;
                }
            }
            if let Some(ref req_set) = supersedes_set
                && !req_set.contains(&id)
            {
                continue;
            }
            if let Some(ref req_set) = superseded_by_set
                && !req_set.contains(&id)
            {
                continue;
            }

            matched.insert(id);
        }

        Ok(matched)
    }

    fn load_search_hit(
        &self,
        project_name: &str,
        id: &str,
        score: f64,
        snippet_override: Option<String>,
    ) -> Result<Option<SearchHit>, AdrError> {
        let mut stmt = self.conn.prepare(
            "SELECT title, status, date, tags_json, path, body FROM adrs WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![id], |row| {
            let title: String = row.get(0)?;
            let status: String = row.get(1)?;
            let date: String = row.get(2)?;
            let tags_json: String = row.get(3)?;
            let path: String = row.get(4)?;
            let body: String = row.get(5)?;
            Ok((title, status, date, tags_json, path, body))
        })?;

        let Some(row_res) = rows.next() else {
            return Ok(None);
        };
        let (title, status_str, date, tags_json, path, body) = row_res?;
        let status = AdrStatus::parse(&status_str).unwrap_or(AdrStatus::Proposed);
        let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
        let snippet = snippet_override.unwrap_or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or(&title)
                .chars()
                .take(160)
                .collect()
        });

        Ok(Some(SearchHit {
            project: project_name.to_string(),
            id: id.to_string(),
            title,
            status,
            date,
            tags,
            path: PathBuf::from(path),
            score,
            snippet,
        }))
    }
}

/// Sanitize arbitrary user text into a safe FTS5 MATCH expression (quoting tokens so `-` or `:` never break FTS5).
fn build_safe_fts_query(raw: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for token in raw.split_whitespace() {
        let cleaned: String = token
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !cleaned.is_empty() {
            terms.push(format!("\"{}\"*", cleaned.replace('"', "")));
        }
    }
    terms.join(" AND ")
}

/// Start a filesystem watcher on `adr_dir`, sending a signal on any create/modify/remove event.
pub fn watch_adr_dir(
    adr_dir: &Path,
    notify_tx: tokio::sync::mpsc::Sender<()>,
) -> Result<RecommendedWatcher, AdrError> {
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if res.is_ok() {
            let _ = notify_tx.try_send(());
        }
    })
    .map_err(|e| AdrError::Store(format!("failed to create file watcher: {}", e)))?;

    if adr_dir.exists() {
        watcher
            .watch(adr_dir, RecursiveMode::NonRecursive)
            .map_err(|e| {
                AdrError::Store(format!(
                    "failed to watch ADR directory '{}': {}",
                    adr_dir.display(),
                    e
                ))
            })?;
    }

    Ok(watcher)
}
