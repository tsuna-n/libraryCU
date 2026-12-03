//! Pluggable local embedding interface and pure-Rust cosine similarity helpers.
//!
//! When no `EmbeddingProvider` is supplied, the RAG core runs with zero vector
//! allocations or model overhead.

use anyhow::Result;

pub trait EmbeddingProvider {
    /// Stable identifier of the embedding model (stored in the cache to detect
    /// model changes and invalidate stale vectors).
    fn model_id(&self) -> &str;

    /// Produce one dense vector per input text. Returned outer length must match
    /// `texts.len()` and all vectors must share a positive, uniform dimension.
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;
}

/// Raw cosine similarity in `[-1.0, 1.0]`. Returns `None` for empty, mismatched,
/// zero-norm, or non-finite vectors.
pub fn cosine_similarity(left: &[f32], right: &[f32]) -> Option<f32> {
    if left.is_empty() || left.len() != right.len() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut norm_left = 0.0_f64;
    let mut norm_right = 0.0_f64;
    for (&a, &b) in left.iter().zip(right.iter()) {
        if !a.is_finite() || !b.is_finite() {
            return None;
        }
        let a = f64::from(a);
        let b = f64::from(b);
        dot += a * b;
        norm_left += a * a;
        norm_right += b * b;
    }
    let denom = norm_left.sqrt() * norm_right.sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return None;
    }
    let sim = (dot / denom).clamp(-1.0, 1.0);
    Some(sim as f32)
}

/// Cosine similarity clamped to `[0.0, 1.0]` for ranking fusion.
pub fn normalized_cosine(left: &[f32], right: &[f32]) -> Option<f32> {
    cosine_similarity(left, right).map(|sim| sim.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockEmbedder;

    impl EmbeddingProvider for MockEmbedder {
        fn model_id(&self) -> &str {
            "mock-v1"
        }

        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            Ok(texts
                .iter()
                .map(|text| {
                    let has_rust = f32::from(u8::from(text.to_lowercase().contains("rust")));
                    let has_sql = f32::from(u8::from(text.to_lowercase().contains("sql")));
                    vec![has_rust, has_sql, 0.1]
                })
                .collect())
        }
    }

    #[test]
    fn cosine_similarity_handles_normal_and_invalid_vectors() {
        let identical = cosine_similarity(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]).unwrap();
        assert!((identical - 1.0).abs() < 1e-5);

        let orthogonal = cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).unwrap();
        assert!(orthogonal.abs() < 1e-5);

        let opposite = cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]).unwrap();
        assert!((opposite + 1.0).abs() < 1e-5);
        assert_eq!(normalized_cosine(&[1.0, 0.0], &[-1.0, 0.0]), Some(0.0));

        assert_eq!(cosine_similarity(&[], &[]), None);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), None);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), None);
        assert_eq!(cosine_similarity(&[f32::NAN, 1.0], &[1.0, 1.0]), None);
    }

    #[test]
    fn mock_provider_ranks_semantically_aligned_texts_higher() {
        let provider = MockEmbedder;
        assert_eq!(provider.model_id(), "mock-v1");
        let vectors = provider
            .embed(&["rust borrow error", "rust ownership fix", "sql deadlock"])
            .unwrap();
        let rust_sim = normalized_cosine(&vectors[0], &vectors[1]).unwrap();
        let sql_sim = normalized_cosine(&vectors[0], &vectors[2]).unwrap();
        assert!(rust_sim > sql_sim);
    }
}
