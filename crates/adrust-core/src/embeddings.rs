use crate::config::EmbeddingsConfig;
use crate::error::AdrError;
use crate::model::AdrDocument;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChunk {
    pub adr_id: String,
    pub section: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedHit {
    pub adr_id: String,
    pub score: f64,
}

/// Split an ADR into a whole-document summary chunk plus one chunk per major `##` section (ADR-0004).
pub fn chunk_adr(doc: &AdrDocument) -> Vec<TextChunk> {
    let mut chunks = Vec::new();
    let tags = doc.frontmatter.tags.join(", ");
    let summary_text = format!(
        "{}: {}\nStatus: {}\nTags: {}\n\n{}",
        doc.frontmatter.id,
        doc.frontmatter.title,
        doc.frontmatter.status.as_str(),
        tags,
        truncate_chars(&doc.body, 2000)
    );
    chunks.push(TextChunk {
        adr_id: doc.frontmatter.id.clone(),
        section: "__summary__".to_string(),
        content: summary_text,
    });

    for sec in &doc.sections {
        let trimmed = sec.content.trim();
        if trimmed.is_empty() {
            continue;
        }
        chunks.push(TextChunk {
            adr_id: doc.frontmatter.id.clone(),
            section: sec.heading.clone(),
            content: format!(
                "{} — {}\n\n{}",
                doc.frontmatter.title,
                sec.heading,
                truncate_chars(trimmed, 2000)
            ),
        });
    }

    chunks
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

pub fn encode_f32_le(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for &v in values {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

pub fn decode_f32_le(bytes: &[u8]) -> Vec<f32> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &arr in chunks {
        out.push(f32::from_le_bytes(arr));
    }
    out
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for i in 0..a.len() {
        let x = a[i] as f64;
        let y = b[i] as f64;
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        (dot / denom) as f32
    }
}

/// Reciprocal Rank Fusion (RRF) combining FTS5 ranked IDs and semantic ranked IDs.
pub fn rrf_fuse(fts_ids: &[String], semantic_ids: &[String], k: f64) -> Vec<RankedHit> {
    let mut scores: BTreeMap<String, f64> = BTreeMap::new();
    for (rank, id) in fts_ids.iter().enumerate() {
        let contrib = 1.0 / (k + (rank as f64) + 1.0);
        *scores.entry(id.clone()).or_insert(0.0) += contrib;
    }
    for (rank, id) in semantic_ids.iter().enumerate() {
        let contrib = 1.0 / (k + (rank as f64) + 1.0);
        *scores.entry(id.clone()).or_insert(0.0) += contrib;
    }

    let mut ranked: Vec<RankedHit> = scores
        .into_iter()
        .map(|(adr_id, score)| RankedHit { adr_id, score })
        .collect();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.adr_id.cmp(&b.adr_id))
    });
    ranked
}

#[derive(Debug, Serialize)]
struct EmbeddingApiRequest {
    model: String,
    input: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingApiResponse {
    data: Vec<EmbeddingApiItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingApiItem {
    index: usize,
    embedding: Vec<f32>,
}

/// OpenAI-compatible / Ollama HTTP embedding client (ADR-0004).
pub struct EmbeddingClient {
    base_url: String,
    model: String,
    api_key: Option<String>,
    http: reqwest::Client,
}

impl EmbeddingClient {
    pub fn from_config(cfg: &EmbeddingsConfig) -> Result<EmbeddingClient, AdrError> {
        let api_key = match &cfg.api_key_env {
            Some(env_name) if !env_name.trim().is_empty() => {
                match std::env::var(env_name) {
                    Ok(val) if !val.trim().is_empty() => Some(val),
                    _ => None,
                }
            }
            _ => None,
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| AdrError::Embedding(format!("failed to build HTTP client: {}", e)))?;

        Ok(EmbeddingClient {
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            model: cfg.model.clone(),
            api_key,
            http,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, AdrError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/embeddings", self.base_url);
        let payload = EmbeddingApiRequest {
            model: self.model.clone(),
            input: texts.to_vec(),
        };

        let mut req = self.http.post(&url).json(&payload);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req.send().await.map_err(|e| {
            AdrError::Embedding(format!("embedding endpoint '{}' unreachable: {}", url, e))
        })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AdrError::Embedding(format!(
                "embedding endpoint returned {}: {}",
                status, body
            )));
        }

        let mut parsed: EmbeddingApiResponse = resp.json().await.map_err(|e| {
            AdrError::Embedding(format!("invalid embedding API JSON response: {}", e))
        })?;
        parsed.data.sort_by_key(|item| item.index);
        if parsed.data.len() != texts.len() {
            return Err(AdrError::Embedding(format!(
                "embedding endpoint returned {} vectors for {} inputs",
                parsed.data.len(),
                texts.len()
            )));
        }
        Ok(parsed.data.into_iter().map(|i| i.embedding).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_f32_vectors_and_computes_cosine() {
        let a = vec![1.0f32, 0.0, 2.0];
        let encoded = encode_f32_le(&a);
        let decoded = decode_f32_le(&encoded);
        assert_eq!(a, decoded);

        let sim_self = cosine_similarity(&a, &a);
        assert!((sim_self - 1.0).abs() < 1e-5);

        let ortho = vec![0.0f32, 5.0, 0.0];
        assert!(cosine_similarity(&a, &ortho).abs() < 1e-5);
    }

    #[test]
    fn fuses_fts_and_semantic_via_rrf() {
        let fts = vec!["ADR-0001".to_string(), "ADR-0002".to_string()];
        let sem = vec!["ADR-0002".to_string(), "ADR-0003".to_string()];
        let fused = rrf_fuse(&fts, &sem, 60.0);
        assert_eq!(fused[0].adr_id, "ADR-0002");
        assert_eq!(fused.len(), 3);
    }
}
