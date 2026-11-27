use std::{borrow::Cow, cmp::Reverse, collections::HashMap};

use serde::Serialize;

use super::document::KnowledgeDocument;

/// Weight for an exact error-code hit; dominates all other signals.
const CODE_WEIGHT: u32 = 1_000;
const IDENTIFIER_WEIGHT: u32 = 500;
/// Weight for a full-query title hit.
const TITLE_WEIGHT: u32 = 100;
/// Weight for an exact tag, keyword, category, or tool hit.
const METADATA_WEIGHT: u32 = 80;
/// Per-term weights, applied for each query term.
const TERM_TITLE_WEIGHT: u32 = 20;
const TERM_BODY_WEIGHT: u32 = 3;
/// Maximum body occurrences counted per term.
const MAX_BODY_HITS: u32 = 5;
const LANGUAGE_MATCH_WEIGHT: u32 = 15;
const PROJECT_CONTEXT_WEIGHT: u32 = 15;
const ENGLISH_MARKER: &str = "<!-- lbc:en -->";
const THAI_MARKER: &str = "<!-- lbc:th -->";
pub const PYTHON_ERROR_FALLBACK_REASON: &str = "python error fallback";

/// Precomputed lookup structures over the knowledge store.
///
/// Building the index normalizes keys once so repeated searches avoid
/// re-lowering every document field on every query.
pub struct KnowledgeIndex {
    documents: Vec<KnowledgeDocument>,
    by_error_code: HashMap<Box<str>, Vec<u32>>,
    by_tag: HashMap<Box<str>, Vec<u32>>,
    by_keyword: HashMap<Box<str>, Vec<u32>>,
    by_category: HashMap<Box<str>, Vec<u32>>,
    by_tool: HashMap<Box<str>, Vec<u32>>,
    by_language: HashMap<Box<str>, Vec<u32>>,
    phrase_postings: Vec<(Box<str>, Vec<u32>)>,
    source_ids_lower: Vec<Box<str>>,
    ids_lower: Vec<Box<str>>,
    error_codes_lower: Vec<Option<Box<str>>>,
    titles: Vec<Box<str>>,
    titles_th: Vec<Option<Box<str>>>,
    bodies: Vec<Box<str>>,
}

#[derive(Clone)]
pub(super) struct Candidate {
    pub(super) position: usize,
    pub(super) score: u32,
    pub(super) match_reason: &'static str,
    pub(super) matched_terms: usize,
    pub(super) query_terms: usize,
    pub(super) phrase_length: usize,
    pub(super) source_weight: u32,
    pub(super) project_context_weight: u32,
    pub(super) same_language: bool,
    pub(super) project_language: Option<String>,
    pub(super) project_tool: Option<String>,
    pub(super) project_framework: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    #[serde(skip_serializing)]
    pub document: KnowledgeDocument,
    pub source_id: String,
    pub title: String,
    pub kind: String,
    pub verification_status: String,
    pub source_locator: String,
    pub score: u32,
    pub match_reason: String,
    /// Additional ranking context; `match_reason` retains its stable primary signal.
    pub ranking_reasons: Vec<String>,
    pub excerpt: String,
    pub matched_terms: usize,
    pub query_terms: usize,
}

impl KnowledgeIndex {
    pub fn build(documents: Vec<KnowledgeDocument>) -> Self {
        let count = documents.len();
        let mut index = Self {
            documents,
            by_error_code: HashMap::new(),
            by_tag: HashMap::new(),
            by_keyword: HashMap::new(),
            by_category: HashMap::new(),
            by_tool: HashMap::new(),
            by_language: HashMap::new(),
            phrase_postings: Vec::new(),
            source_ids_lower: Vec::with_capacity(count),
            ids_lower: Vec::with_capacity(count),
            error_codes_lower: Vec::with_capacity(count),
            titles: Vec::with_capacity(count),
            titles_th: Vec::with_capacity(count),
            bodies: Vec::with_capacity(count),
        };
        let mut phrase_map: HashMap<String, Vec<u32>> = HashMap::new();
        for (pos_usize, document) in index.documents.iter().enumerate() {
            let position = pos_usize as u32;
            let metadata = &document.metadata;
            index
                .source_ids_lower
                .push(document.source_id.to_lowercase().into_boxed_str());
            index
                .ids_lower
                .push(metadata.id.to_lowercase().into_boxed_str());
            if let Some(code) = metadata.error_code.as_deref() {
                let lowered = code.to_lowercase();
                index
                    .by_error_code
                    .entry(lowered.clone().into_boxed_str())
                    .or_default()
                    .push(position);
                index.error_codes_lower.push(Some(lowered.into_boxed_str()));
            } else {
                index.error_codes_lower.push(None);
            }
            for tag in &metadata.tags {
                add_lookup_value(&mut index.by_tag, tag, position);
                add_phrase_value(&mut phrase_map, tag, position);
            }
            if let Some(framework) = &metadata.framework {
                add_lookup_value(&mut index.by_tag, framework, position);
                add_phrase_value(&mut phrase_map, framework, position);
            }
            for keyword in &metadata.keywords {
                add_lookup_value(&mut index.by_keyword, keyword, position);
                add_phrase_value(&mut phrase_map, keyword, position);
            }
            if let Some(category) = metadata.category.as_deref() {
                add_lookup_value(&mut index.by_category, category, position);
            }
            if let Some(tool) = metadata.tool.as_deref() {
                add_lookup_value(&mut index.by_tool, tool, position);
            }
            if let Some(language) = metadata.language.as_deref() {
                add_language_value(&mut index.by_language, language, position);
            }
            index
                .titles
                .push(document.title.to_lowercase().into_boxed_str());
            index.titles_th.push(
                metadata
                    .title_th
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(|title| title.to_lowercase().into_boxed_str()),
            );
            index
                .bodies
                .push(document.body.to_lowercase().into_boxed_str());
        }
        for map in [
            &mut index.by_error_code,
            &mut index.by_tag,
            &mut index.by_keyword,
            &mut index.by_category,
            &mut index.by_tool,
            &mut index.by_language,
        ] {
            for positions in map.values_mut() {
                positions.dedup();
            }
        }
        let mut phrase_postings: Vec<(Box<str>, Vec<u32>)> = phrase_map
            .into_iter()
            .map(|(phrase, mut positions)| {
                positions.dedup();
                (phrase.into_boxed_str(), positions)
            })
            .collect();
        phrase_postings.sort_by(|left, right| left.0.cmp(&right.0));
        index.phrase_postings = phrase_postings;
        index
    }

    pub fn len(&self) -> usize {
        self.documents.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    pub fn documents(&self) -> &[KnowledgeDocument] {
        &self.documents
    }

    pub(super) fn title_lower(&self, position: usize) -> &str {
        &self.titles[position]
    }

    pub(super) fn title_th_lower(&self, position: usize) -> Option<&str> {
        self.titles_th[position].as_deref()
    }

    pub(super) fn body_lower(&self, position: usize) -> &str {
        &self.bodies[position]
    }

    pub(super) fn source_id_lower(&self, position: usize) -> &str {
        &self.source_ids_lower[position]
    }

    pub(super) fn id_lower(&self, position: usize) -> &str {
        &self.ids_lower[position]
    }

    pub(super) fn error_code_lower(&self, position: usize) -> Option<&str> {
        self.error_codes_lower[position].as_deref()
    }

    /// Exact error-code lookup, the strongest retrieval signal.
    pub fn lookup_error_code(&self, code: &str) -> Vec<&KnowledgeDocument> {
        self.by_error_code
            .get(code.trim().to_lowercase().as_str())
            .map(|positions| {
                positions
                    .iter()
                    .map(|&position| &self.documents[position as usize])
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn search(&self, query: &str) -> Vec<SearchResult> {
        let language = if query.chars().any(is_thai) {
            "th"
        } else {
            "en"
        };
        self.search_with_language(query, language)
    }

    pub(super) fn has_explicit_identifier(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        (0..self.documents.len()).any(|pos| {
            contains_identifier(&query, &self.source_ids_lower[pos])
                || query == *self.ids_lower[pos]
        })
    }

    pub fn search_with_language(&self, query: &str, language: &str) -> Vec<SearchResult> {
        self.search_with_context(query, language, None, |_, _, candidates| candidates)
    }

    pub(super) fn search_with_project(
        &self,
        query: &str,
        language: &str,
        project: &crate::scanner::ProjectInfo,
        select: impl FnOnce(&str, &KnowledgeIndex, Vec<Candidate>) -> Vec<Candidate>,
    ) -> Vec<SearchResult> {
        self.search_with_context(query, language, Some(project), select)
    }

    fn search_with_context(
        &self,
        query: &str,
        language: &str,
        project: Option<&crate::scanner::ProjectInfo>,
        select: impl FnOnce(&str, &KnowledgeIndex, Vec<Candidate>) -> Vec<Candidate>,
    ) -> Vec<SearchResult> {
        let normalized = query.trim().to_lowercase();
        if normalized.is_empty() {
            return Vec::new();
        }
        let terms = query_terms(&normalized);
        let compound_identifiers = compound_underscore_tokens(&normalized);
        let query_language = query_language(query);
        let doc_count = self.documents.len();
        let words_per_doc = terms.len().div_ceil(64).max(1);

        let mut scores = vec![0u32; doc_count];
        let mut term_bits = vec![0u64; doc_count * words_per_doc];
        let mut meta_bits = vec![0u64; doc_count * words_per_doc];
        let mut reasons = vec!["keyword match"; doc_count];
        let mut best_signal = vec![0u32; doc_count];
        let mut phrase_lengths = vec![0usize; doc_count];
        let mut term_doc_freq = vec![0usize; terms.len()];
        let mut query_phrases: Vec<&str> = Vec::new();

        let set_bit = |bits: &mut [u64], pos: usize, term_idx: usize| -> bool {
            let word = pos * words_per_doc + (term_idx >> 6);
            let mask = 1u64 << (term_idx & 63);
            let was_set = (bits[word] & mask) != 0;
            bits[word] |= mask;
            !was_set
        };
        let has_bit = |bits: &[u64], pos: usize, term_idx: usize| -> bool {
            let word = pos * words_per_doc + (term_idx >> 6);
            let mask = 1u64 << (term_idx & 63);
            (bits[word] & mask) != 0
        };
        let count_bits = |bits: &[u64], pos: usize| -> usize {
            let start = pos * words_per_doc;
            bits[start..start + words_per_doc]
                .iter()
                .map(|w| w.count_ones() as usize)
                .sum()
        };

        // `signal` orders which match is reported: the strongest signal seen wins.
        let credit = |scores: &mut [u32],
                      best_signal: &mut [u32],
                      reasons: &mut [&'static str],
                      position: usize,
                      score: u32,
                      signal: u32,
                      reason: &'static str| {
            scores[position] += score;
            if signal > best_signal[position] {
                best_signal[position] = signal;
                reasons[position] = reason;
            }
        };

        for (code, positions) in &self.by_error_code {
            if contains_term(&normalized, code) {
                for &pos in positions {
                    let position = pos as usize;
                    credit(
                        &mut scores,
                        &mut best_signal,
                        &mut reasons,
                        position,
                        CODE_WEIGHT,
                        CODE_WEIGHT,
                        "exact error code",
                    );
                }
            }
        }
        for position in 0..doc_count {
            let source_id = &self.source_ids_lower[position];
            if contains_identifier(&normalized, source_id)
                || normalized == *self.ids_lower[position]
            {
                credit(
                    &mut scores,
                    &mut best_signal,
                    &mut reasons,
                    position,
                    IDENTIFIER_WEIGHT,
                    IDENTIFIER_WEIGHT,
                    "exact identifier",
                );
                for (index, term) in terms.iter().enumerate() {
                    if contains_term(source_id, term) {
                        set_bit(&mut term_bits, position, index);
                    }
                }
            }
            let title = &self.titles[position];
            let title_th = self.titles_th[position].as_deref();
            if contains_term(title, &normalized)
                || title_th.is_some_and(|th| contains_term(th, &normalized))
            {
                credit(
                    &mut scores,
                    &mut best_signal,
                    &mut reasons,
                    position,
                    TITLE_WEIGHT,
                    TITLE_WEIGHT,
                    "title match",
                );
            }
            for (term_index, term) in terms.iter().enumerate() {
                let mut term_hit = false;
                if contains_term(title, term) || title_th.is_some_and(|th| contains_term(th, term))
                {
                    set_bit(&mut term_bits, position, term_index);
                    term_hit = true;
                    credit(
                        &mut scores,
                        &mut best_signal,
                        &mut reasons,
                        position,
                        TERM_TITLE_WEIGHT,
                        TERM_TITLE_WEIGHT,
                        "keyword match",
                    );
                }
                let hits = term_matches(&self.bodies[position], term)
                    .take(MAX_BODY_HITS as usize)
                    .count() as u32;
                if hits > 0 {
                    set_bit(&mut term_bits, position, term_index);
                    term_hit = true;
                    credit(
                        &mut scores,
                        &mut best_signal,
                        &mut reasons,
                        position,
                        TERM_BODY_WEIGHT * hits,
                        TERM_BODY_WEIGHT,
                        "keyword match",
                    );
                }
                if !term_hit && let Some(stem) = singular_fallback(term) {
                    let stem_title = contains_term(title, &stem)
                        || title_th.is_some_and(|th| contains_term(th, &stem));
                    if stem_title {
                        set_bit(&mut term_bits, position, term_index);
                        credit(
                            &mut scores,
                            &mut best_signal,
                            &mut reasons,
                            position,
                            TERM_TITLE_WEIGHT / 2,
                            TERM_TITLE_WEIGHT / 2,
                            "keyword match",
                        );
                    } else {
                        let stem_hits =
                            term_matches(&self.bodies[position], &stem).take(3).count() as u32;
                        if stem_hits > 0 {
                            set_bit(&mut term_bits, position, term_index);
                            credit(
                                &mut scores,
                                &mut best_signal,
                                &mut reasons,
                                position,
                                (TERM_BODY_WEIGHT * stem_hits).max(2),
                                TERM_BODY_WEIGHT,
                                "keyword match",
                            );
                        }
                    }
                }
            }
            for compound in &compound_identifiers {
                let in_title = contains_term(title, compound)
                    || title_th.is_some_and(|th| contains_term(th, compound));
                let body_hits = term_matches(&self.bodies[position], compound)
                    .take(MAX_BODY_HITS as usize)
                    .count() as u32;
                if in_title || body_hits > 0 {
                    if in_title {
                        credit(
                            &mut scores,
                            &mut best_signal,
                            &mut reasons,
                            position,
                            TERM_TITLE_WEIGHT,
                            TERM_TITLE_WEIGHT,
                            "keyword match",
                        );
                    }
                    if body_hits > 0 {
                        credit(
                            &mut scores,
                            &mut best_signal,
                            &mut reasons,
                            position,
                            TERM_BODY_WEIGHT * body_hits,
                            TERM_BODY_WEIGHT,
                            "keyword match",
                        );
                    }
                    for (term_index, term) in terms.iter().enumerate() {
                        if compound.split('_').any(|part| part == term) {
                            set_bit(&mut term_bits, position, term_index);
                        }
                    }
                }
            }
        }
        for (term_index, key) in terms.iter().enumerate() {
            let mut lookup_key = |lookup: &str| {
                for positions in [
                    self.by_tag.get(lookup),
                    self.by_keyword.get(lookup),
                    self.by_category.get(lookup),
                    self.by_tool.get(lookup),
                ]
                .into_iter()
                .flatten()
                {
                    for &pos in positions {
                        let position = pos as usize;
                        set_bit(&mut term_bits, position, term_index);
                        if set_bit(&mut meta_bits, position, term_index) {
                            credit(
                                &mut scores,
                                &mut best_signal,
                                &mut reasons,
                                position,
                                METADATA_WEIGHT,
                                METADATA_WEIGHT,
                                "metadata match",
                            );
                        }
                    }
                }
            };
            lookup_key(key.as_str());
            if let Some(stem) = singular_fallback(key) {
                for positions in [
                    self.by_tag.get(stem.as_ref()),
                    self.by_keyword.get(stem.as_ref()),
                    self.by_category.get(stem.as_ref()),
                    self.by_tool.get(stem.as_ref()),
                ]
                .into_iter()
                .flatten()
                {
                    for &pos in positions {
                        let position = pos as usize;
                        if !has_bit(&meta_bits, position, term_index) {
                            set_bit(&mut term_bits, position, term_index);
                            if set_bit(&mut meta_bits, position, term_index) {
                                credit(
                                    &mut scores,
                                    &mut best_signal,
                                    &mut reasons,
                                    position,
                                    METADATA_WEIGHT / 2,
                                    METADATA_WEIGHT / 2,
                                    "metadata match",
                                );
                            }
                        }
                    }
                }
            }
            if let Some(positions) = self.by_language.get(key.as_str()) {
                for &pos in positions {
                    let position = pos as usize;
                    set_bit(&mut term_bits, position, term_index);
                    if !has_bit(&meta_bits, position, term_index) {
                        credit(
                            &mut scores,
                            &mut best_signal,
                            &mut reasons,
                            position,
                            LANGUAGE_MATCH_WEIGHT,
                            LANGUAGE_MATCH_WEIGHT,
                            "keyword match",
                        );
                    }
                }
            }
        }

        // Multiword (or hyphenated) metadata is evidence only when the whole phrase is present.
        // Individual generic words must not masquerade as a phrase match.
        for (phrase, positions) in &self.phrase_postings {
            if contains_term(&normalized, phrase) {
                let phrase_char_len = phrase.chars().count();
                for &pos in positions {
                    let position = pos as usize;
                    phrase_lengths[position] = phrase_lengths[position].max(phrase_char_len);
                    credit(
                        &mut scores,
                        &mut best_signal,
                        &mut reasons,
                        position,
                        METADATA_WEIGHT,
                        METADATA_WEIGHT,
                        "metadata match",
                    );
                    for (index, term) in terms.iter().enumerate() {
                        if contains_term(phrase, term) {
                            set_bit(&mut term_bits, position, index);
                        }
                    }
                }
                query_phrases.push(phrase.as_ref());
            }
        }

        for position in 0..doc_count {
            for (term_index, freq) in term_doc_freq.iter_mut().enumerate() {
                if has_bit(&term_bits, position, term_index) {
                    *freq += 1;
                }
            }
        }

        for position in 0..doc_count {
            let hits = count_bits(&term_bits, position);
            if hits > 0 {
                scores[position] += hits as u32 * 25;
                if doc_count >= 4 {
                    for (term_index, &df) in term_doc_freq.iter().enumerate() {
                        if df > 0 && has_bit(&term_bits, position, term_index) {
                            let idf_bonus = ((doc_count / df).min(8) as u32) * 2;
                            scores[position] += idf_bonus;
                        }
                    }
                }
            }
            // The same symptom in ordinary Markdown carries the same phrase signal.
            for &phrase in &query_phrases {
                if contains_term(&self.titles[position], phrase)
                    || self.titles_th[position]
                        .as_deref()
                        .is_some_and(|th| contains_term(th, phrase))
                    || contains_term(&self.bodies[position], phrase)
                {
                    phrase_lengths[position] = phrase_lengths[position].max(phrase.chars().count());
                }
            }
        }

        if looks_like_python_failure(&normalized) {
            for position in 0..doc_count {
                if self.documents[position].metadata.id == "python-traceback-playbook"
                    && !matches!(reasons[position], "exact error code" | "title match")
                    && (terms.is_empty() || count_bits(&term_bits, position) * 3 < terms.len() * 2)
                {
                    scores[position] = scores[position].max(1);
                    reasons[position] = PYTHON_ERROR_FALLBACK_REASON;
                }
            }
        }

        // An explicit language is useful context for weak lexical matches.
        // Exact error codes still take priority, and unclassified user notes remain eligible.
        if let Some(language) = query_language {
            for (position, document) in self.documents.iter().enumerate() {
                if best_signal[position] < IDENTIFIER_WEIGHT
                    && let Some(other) = document
                        .metadata
                        .language
                        .as_deref()
                        .and_then(language_family)
                    && language != other
                {
                    scores[position] = 0;
                }
            }
        }

        let mut candidates: Vec<Candidate> = (0..doc_count)
            .filter(|&position| scores[position] > 0)
            .map(|position| {
                let document = &self.documents[position];
                let sw = source_weight(&document.source);
                let same_language = query_language.is_some_and(|lang| {
                    document
                        .metadata
                        .language
                        .as_deref()
                        .and_then(language_family)
                        == Some(lang)
                });
                let mut candidate = Candidate {
                    position,
                    score: scores[position] + sw,
                    match_reason: reasons[position],
                    matched_terms: count_bits(&term_bits, position),
                    query_terms: terms.len(),
                    phrase_length: phrase_lengths[position],
                    source_weight: sw,
                    project_context_weight: 0,
                    same_language,
                    project_language: None,
                    project_tool: None,
                    project_framework: None,
                };
                if let Some(project) = project
                    && candidate_is_adequate(&candidate)
                {
                    let metadata = &document.metadata;
                    let mut context_count = 0u32;
                    if let Some(doc_lang) = &metadata.language
                        && let Some(detected) = project.languages.iter().find(|detected| {
                            doc_lang.eq_ignore_ascii_case(detected)
                                || language_family(&doc_lang.to_lowercase()).is_some_and(|family| {
                                    language_family(&detected.to_lowercase()) == Some(family)
                                })
                        })
                    {
                        candidate.project_language = Some(detected.clone());
                        context_count += 1;
                    }
                    if let Some(tool) = &metadata.tool
                        && let Some(detected) = project
                            .build_systems
                            .iter()
                            .chain(&project.containers)
                            .find(|detected| tool.eq_ignore_ascii_case(detected))
                    {
                        candidate.project_tool = Some(detected.clone());
                        context_count += 1;
                    }
                    if let Some(framework) = &metadata.framework
                        && let Some(detected) = project
                            .frameworks
                            .iter()
                            .find(|detected| framework.eq_ignore_ascii_case(detected))
                    {
                        candidate.project_framework = Some(detected.clone());
                        context_count += 1;
                    }
                    let cw = context_count * PROJECT_CONTEXT_WEIGHT;
                    candidate.project_context_weight = cw;
                    candidate.score += cw;
                }
                candidate
            })
            .collect();

        candidates.sort_by(|left, right| {
            let left_doc = &self.documents[left.position];
            let right_doc = &self.documents[right.position];
            (right.match_reason == "exact error code")
                .cmp(&(left.match_reason == "exact error code"))
                .then_with(|| {
                    (right.match_reason == "exact identifier")
                        .cmp(&(left.match_reason == "exact identifier"))
                })
                .then_with(|| {
                    // Matching a diagnostic code already establishes comparable
                    // relevance. Generic diagnostic words should not displace
                    // this project's previously recorded solution.
                    if left.match_reason == "exact error code"
                        && right.match_reason == "exact error code"
                    {
                        right.source_weight.cmp(&left.source_weight)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    (right.match_reason == "title match").cmp(&(left.match_reason == "title match"))
                })
                .then_with(|| right.phrase_length.cmp(&left.phrase_length))
                .then_with(|| right.score.cmp(&left.score))
                .then_with(|| left_doc.title.cmp(&right_doc.title))
                .then_with(|| left_doc.source_id.cmp(&right_doc.source_id))
                .then_with(|| left_doc.path.cmp(&right_doc.path))
        });

        let selected = select(&normalized, self, candidates);
        selected
            .into_iter()
            .map(|candidate| {
                let document = &self.documents[candidate.position];
                let mut localized = document.clone();
                if language == "th"
                    && let Some(title) = &document.metadata.title_th
                    && !title.trim().is_empty()
                {
                    localized.title.clone_from(title);
                }
                let body = localized_body(&document.body, language);
                if body.len() != document.body.len() {
                    localized.body.clear();
                    localized.body.push_str(body);
                }
                let mut ranking_reasons = vec![candidate.match_reason.to_owned()];
                if candidate.source_weight > 0 {
                    ranking_reasons.push(format!("source preference: {}", document.source));
                }
                if candidate.same_language {
                    ranking_reasons.push("same language".to_owned());
                }
                if let Some(detected) = candidate.project_language {
                    ranking_reasons.push(format!("project language: {detected}"));
                }
                if let Some(detected) = candidate.project_tool {
                    ranking_reasons.push(format!("project tool: {detected}"));
                }
                if let Some(detected) = candidate.project_framework {
                    ranking_reasons.push(format!("project framework: {detected}"));
                }
                let code = localized
                    .metadata
                    .error_code
                    .as_deref()
                    .filter(|_| candidate.match_reason == "exact error code");
                let excerpt = make_excerpt(&localized.body, &terms, code);
                SearchResult {
                    source_id: localized.source_id.clone(),
                    title: localized.title.clone(),
                    kind: localized.kind.clone(),
                    verification_status: localized.verification_status.clone(),
                    source_locator: localized.path.clone(),
                    score: candidate.score,
                    match_reason: candidate.match_reason.to_owned(),
                    ranking_reasons,
                    document: localized,
                    excerpt,
                    matched_terms: candidate.matched_terms,
                    query_terms: candidate.query_terms,
                }
            })
            .collect()
    }
}

pub(super) fn candidate_is_adequate(candidate: &Candidate) -> bool {
    candidate.match_reason != PYTHON_ERROR_FALLBACK_REASON
        && (matches!(
            candidate.match_reason,
            "exact error code" | "exact identifier" | "title match"
        ) || (candidate.query_terms > 0
            && candidate.matched_terms * 3 >= candidate.query_terms * 2))
}

// A bounded preference applies only after a real match. Stronger signals and
// complete metadata phrases still take priority for lexical matches. Among exact
// code matches, source preference wins before generic message overlap.
// Source alone cannot create a hit.
pub(super) fn source_weight(source: &str) -> u32 {
    match source {
        "project" => 30,
        "user" => 20,
        source if source.starts_with("package:") => 10,
        _ => 0,
    }
}

pub(super) fn contains_identifier(query: &str, id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let identifier = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | ':');
    query.match_indices(id).any(|(start, _)| {
        !query[..start].chars().next_back().is_some_and(identifier)
            && !query[start + id.len()..]
                .chars()
                .next()
                .is_some_and(identifier)
    })
}

fn localized_body<'a>(body: &'a str, language: &str) -> &'a str {
    let Some((_, after_english)) = body.split_once(ENGLISH_MARKER) else {
        return body;
    };
    let Some((english, thai)) = after_english.split_once(THAI_MARKER) else {
        return body;
    };
    if language == "th" {
        thai.trim()
    } else {
        english.trim()
    }
}

fn add_lookup_value(map: &mut HashMap<Box<str>, Vec<u32>>, value: &str, position: u32) {
    let normalized = value.to_lowercase();
    map.entry(normalized.clone().into_boxed_str())
        .or_default()
        .push(position);
    if normalized.chars().any(is_thai) {
        for fragment in query_terms(&normalized) {
            if fragment != normalized {
                map.entry(fragment.into_boxed_str())
                    .or_default()
                    .push(position);
            }
        }
    }
}

fn add_phrase_value(map: &mut HashMap<String, Vec<u32>>, value: &str, position: u32) {
    let normalized = value.to_lowercase();
    if normalized.contains(' ') || normalized.chars().any(is_thai) {
        map.entry(normalized.clone()).or_default().push(position);
    }
    if normalized.contains('-') {
        let spaced = normalized.replace('-', " ");
        if spaced.split_whitespace().count() > 1 {
            map.entry(spaced).or_default().push(position);
        }
    }
}

fn add_language_value(map: &mut HashMap<Box<str>, Vec<u32>>, value: &str, position: u32) {
    let normalized = value.trim().to_lowercase();
    if normalized.is_empty() {
        return;
    }
    map.entry(normalized.clone().into_boxed_str())
        .or_default()
        .push(position);
    if let Some(family) = language_family(&normalized) {
        if family != normalized {
            map.entry(family.into()).or_default().push(position);
        }
        let aliases: &[&str] = match family {
            "rust" => &["rustc", "cargo"],
            "python" => &["pytest"],
            "javascript" => &["node", "nodejs", "typescript"],
            _ => &[],
        };
        for &alias in aliases {
            if alias != normalized {
                map.entry(alias.into()).or_default().push(position);
            }
        }
    }
}

fn singular_fallback(term: &str) -> Option<Cow<'_, str>> {
    if term.len() < 5 || !term.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if term.ends_with("ies") && term.len() >= 6 {
        return Some(Cow::Owned(format!("{}y", &term[..term.len() - 3])));
    }
    if term.ends_with("sses")
        || term.ends_with("ches")
        || term.ends_with("shes")
        || term.ends_with("xes")
        || term.ends_with("zes")
    {
        return Some(Cow::Borrowed(&term[..term.len() - 2]));
    }
    if term.ends_with('s')
        && !term.ends_with("ss")
        && !term.ends_with("us")
        && !term.ends_with("is")
        && !term.ends_with("as")
    {
        return Some(Cow::Borrowed(&term[..term.len() - 1]));
    }
    None
}

fn compound_underscore_tokens(normalized: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    for token in normalized.split(|character: char| {
        !character.is_alphanumeric()
            && character != '_'
            && !matches!(character, '\u{0e31}' | '\u{0e34}'..='\u{0e3a}' | '\u{0e47}'..='\u{0e4e}')
    }) {
        if token.contains('_')
            && token.split('_').filter(|part| !part.is_empty()).count() >= 2
            && !tokens.contains(&token)
        {
            tokens.push(token);
        }
    }
    tokens
}

fn query_terms(normalized: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for raw_term in normalized.split(|character: char| {
        !character.is_alphanumeric()
            && !matches!(character, '\u{0e31}' | '\u{0e34}'..='\u{0e3a}' | '\u{0e47}'..='\u{0e4e}')
    }) {
        let term = trim_thai_question_words(raw_term);
        if term.chars().count() <= 1 || is_stopword(term) {
            continue;
        }
        if term.chars().any(is_thai) && term.chars().count() > 4 {
            let characters: Vec<_> = term.chars().collect();
            for window in characters.windows(3) {
                let fragment: String = window.iter().collect();
                if !terms.contains(&fragment) {
                    terms.push(fragment);
                }
            }
        } else if !terms.iter().any(|existing| existing == term) {
            terms.push(term.to_owned());
        }
    }
    terms
}

pub(crate) fn contains_term(text: &str, term: &str) -> bool {
    term_matches(text, term).next().is_some()
}

fn language_family(value: &str) -> Option<&'static str> {
    match value {
        "rust" | "rustc" | "cargo" => Some("rust"),
        "python" | "pytest" | "ไพทอน" => Some("python"),
        "typescript" | "javascript" | "node" | "nodejs" | "node.js" => Some("javascript"),
        "go" => Some("go"),
        _ => None,
    }
}

fn query_language(query: &str) -> Option<&'static str> {
    let mut language = None;
    for word in query.split(|c: char| !c.is_alphanumeric()) {
        // Lowercase 'go' is also an ordinary English verb.
        if word == "go" {
            continue;
        }
        if let Some(found) = language_family(&word.to_lowercase()) {
            if language.is_some_and(|previous| previous != found) {
                return None;
            }
            language = Some(found);
        }
    }
    language
}

fn term_matches<'a>(text: &'a str, term: &'a str) -> impl Iterator<Item = (usize, &'a str)> {
    let thai = term.chars().any(is_thai);
    text.match_indices(term).filter(move |(start, _)| {
        !term.is_empty()
            && (thai || {
                let word = |c: char| c.is_alphanumeric() || c == '_';
                !text[..*start].chars().next_back().is_some_and(word)
                    && !text[start + term.len()..].chars().next().is_some_and(word)
            })
    })
}

fn trim_thai_question_words(mut term: &str) -> &str {
    loop {
        let before = term;
        for prefix in ["ขอวิธีแก้", "อยากรู้", "แก้ปัญหา", "วิธีแก้", "ช่วยแก้", "ทำไม", "ปัญหา"]
        {
            if let Some(rest) = term.strip_prefix(prefix) {
                term = rest;
                break;
            }
        }
        for suffix in ["อย่างไร", "ยังไง", "ครับ", "ค่ะ", "นะคะ", "หน่อย"]
        {
            if let Some(rest) = term.strip_suffix(suffix) {
                term = rest;
                break;
            }
        }
        if term == before {
            break;
        }
    }
    term
}

pub(crate) fn is_thai(character: char) -> bool {
    ('\u{0E00}'..='\u{0E7F}').contains(&character)
}

fn is_stopword(term: &str) -> bool {
    matches!(
        term,
        "a" | "am"
            | "an"
            | "and"
            | "are"
            | "be"
            | "been"
            | "being"
            | "can"
            | "could"
            | "did"
            | "do"
            | "does"
            | "for"
            | "had"
            | "has"
            | "have"
            | "how"
            | "i"
            | "in"
            | "is"
            | "it"
            | "my"
            | "of"
            | "on"
            | "or"
            | "should"
            | "the"
            | "this"
            | "to"
            | "was"
            | "we"
            | "were"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "why"
            | "will"
            | "with"
            | "work"
            | "works"
            | "would"
            | "you"
            | "your"
            | "แก้"
            | "ปัญหา"
            | "วิธี"
            | "อย่างไร"
            | "ยังไง"
            | "ทำไม"
            | "อะไร"
            | "คือ"
            | "ครับ"
            | "ค่ะ"
            | "นะคะ"
            | "หน่อย"
    )
}

fn looks_like_python_failure(normalized: &str) -> bool {
    let words: Vec<_> = normalized
        .split(|c: char| !c.is_alphanumeric() && c != '.')
        .collect();
    let python_context = [
        "python",
        "ไพทอน",
        "pip",
        "pytest",
        "asyncio",
        "fastapi",
        "uvicorn",
        "pydantic",
        "sqlite3",
    ]
    .iter()
    .any(|signal| words.contains(signal))
        || words.iter().any(|word| word.ends_with(".py"));
    if normalized.contains("traceback (most recent call last)")
        || (python_context
            && (words.iter().any(|word| {
                word.ends_with("error")
                    || word.ends_with("exception")
                    || matches!(*word, "failed" | "failure")
            }) || normalized.contains("ข้อผิดพลาด")
                || normalized.contains("ผิดพลาด")))
    {
        return true;
    }

    normalized
        .split(|character: char| !character.is_alphanumeric())
        .any(|term| {
            matches!(
                term,
                "indentationerror"
                    | "modulenotfounderror"
                    | "taberror"
                    | "unboundlocalerror"
                    | "unicodedecodeerror"
                    | "unicodeencodeerror"
                    | "zerodivisionerror"
            )
        })
}

fn make_excerpt(body: &str, terms: &[String], code: Option<&str>) -> String {
    // Detect multiline secrets before paragraph selection can discard their markers.
    let redacted = crate::security::redact_sensitive_cow(body);
    let body = redacted.as_ref();
    let code = code.map(str::to_lowercase);
    let selected = body
        .split("\n\n")
        .map(str::trim)
        .filter(|part| {
            !part.is_empty()
                && !part.starts_with('#')
                && !part.starts_with("```")
                && !part.starts_with("<!--")
        })
        .enumerate()
        .max_by_key(|(index, paragraph)| {
            let lowered = paragraph.to_lowercase();
            (
                code.as_ref()
                    .is_some_and(|code| contains_term(&lowered, code)),
                terms
                    .iter()
                    .filter(|term| contains_term(&lowered, term))
                    .count(),
                Reverse(*index),
            )
        })
        .map(|(_, paragraph)| paragraph)
        .unwrap_or_else(|| body.trim());
    let end = selected
        .char_indices()
        .nth(700)
        .map_or(selected.len(), |(end, _)| end);
    selected[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::KnowledgeMetadata;

    #[test]
    fn excerpts_prefer_exact_codes_and_preserve_source_whitespace() {
        let body = "Restart the service. Restart the service.\n\nERR_LOCK_TIMEOUT: retry after the lock clears.\n  Check the current lock owner.";
        let excerpt = make_excerpt(
            body,
            &["restart".into(), "service".into()],
            Some("err_lock_timeout"),
        );
        assert_eq!(
            excerpt,
            "ERR_LOCK_TIMEOUT: retry after the lock clears.\n  Check the current lock owner."
        );
        assert!(body.contains(&excerpt));
    }

    #[test]
    fn comparable_evidence_prefers_project_user_package_then_builtin() {
        let documents = ["builtin", "package:local", "user", "project"]
            .into_iter()
            .map(|source| {
                let mut item = document(
                    "shared",
                    "Database borrow",
                    "Borrow the value.",
                    KnowledgeMetadata {
                        error_code: Some("E0308".into()),
                        language: Some("rust".into()),
                        ..Default::default()
                    },
                );
                item.source = source.to_owned();
                item.source_id = format!("{source}:shared");
                item
            })
            .collect();
        let index = KnowledgeIndex::build(documents);
        let results = index.search("Rust E0308");
        assert_eq!(
            results
                .iter()
                .map(|r| r.source_id.as_str())
                .collect::<Vec<_>>(),
            [
                "project:shared",
                "user:shared",
                "package:local:shared",
                "builtin:shared"
            ]
        );
        assert!(
            results[0]
                .ranking_reasons
                .contains(&"same language".to_owned())
        );
        assert!(
            results[0]
                .ranking_reasons
                .contains(&"source preference: project".to_owned())
        );
        assert!(index.search("intergalactic unrelated nebula").is_empty());
        let qualified = index.search("user:shared");
        assert_eq!(qualified[0].source_id, "user:shared");
        assert_eq!(qualified[0].match_reason, "exact identifier");
        assert_eq!(index.search("shared")[0].source_id, "project:shared");
    }

    #[test]
    fn source_preference_cannot_outvote_an_exact_code_and_ids_are_whole() {
        let mut weak = document(
            "weak",
            "Rust borrow",
            "E0308 borrow database",
            KnowledgeMetadata::default(),
        );
        weak.source = "project".into();
        weak.source_id = "project:weak".into();
        let mut exact = document(
            "diagnostic",
            "Mismatched types",
            "Use a borrow.",
            KnowledgeMetadata {
                error_code: Some("E0308".into()),
                ..Default::default()
            },
        );
        exact.source = "builtin".into();
        exact.source_id = "builtin:diagnostic".into();
        let index = KnowledgeIndex::build(vec![weak, exact]);
        assert_eq!(
            index.search("E0308 Rust borrow database")[0].source_id,
            "builtin:diagnostic"
        );
        assert!(!contains_identifier("project:note-extra", "note"));
        assert!(!contains_identifier("project:note", "note"));
        assert!(contains_identifier(
            "inspect `project:note`",
            "project:note"
        ));
        assert!(contains_identifier("inspect note", "note"));
    }

    #[test]
    fn weak_project_overlap_does_not_displace_specific_generic_knowledge() {
        let mut local = document(
            "local",
            "Recovery",
            "cedar recovery",
            KnowledgeMetadata::default(),
        );
        local.source = "project".into();
        let generic = document(
            "generic",
            "Cedar recovery",
            "cedar recovery",
            KnowledgeMetadata {
                keywords: vec!["cedar".into()],
                ..Default::default()
            },
        );
        let results = KnowledgeIndex::build(vec![local, generic]).search("cedar recovery guide");
        assert_eq!(results[0].document.metadata.id, "generic");
    }

    #[test]
    fn thai_combining_marks_stay_in_words_and_punctuation_still_separates_them() {
        let terms = query_terms("หาไฟล์ไม่เจอ");
        assert!(terms.iter().any(|term| term.contains('\u{0e4c}')));
        assert!(terms.iter().any(|term| term.contains('\u{0e48}')));
        assert_eq!(query_terms("ช่วยแก้หาไฟล์ไม่เจออย่างไร"), terms);
        assert!(
            query_terms("ไฟล์๚หาย")
                .iter()
                .all(|term| !term.contains('๚'))
        );
    }

    #[test]
    fn repeated_terms_cannot_outvote_exact_codes_or_inflate_coverage() {
        let index = KnowledgeIndex::build(vec![
            document(
                "exact",
                "Moved value",
                "Use a borrow.",
                KnowledgeMetadata {
                    error_code: Some("E0382".into()),
                    ..Default::default()
                },
            ),
            document(
                "port",
                "Port port port",
                "port port port",
                KnowledgeMetadata {
                    keywords: vec!["port".into()],
                    ..Default::default()
                },
            ),
        ]);
        let results = index.search(&format!("E0382 {}", "port ".repeat(90)));
        assert_eq!(results[0].document.metadata.id, "exact");
        assert_eq!(results[0].query_terms, 2);
        assert_eq!(results[1].query_terms, 2);
        assert_eq!(results[1].matched_terms, 1);
    }

    #[test]
    fn latin_terms_and_underscore_codes_require_word_boundaries() {
        assert!(!contains_term("whitespace ", ""));
        assert!(!contains_term("exports important pipeline", "port"));
        assert!(!contains_term(
            "MY_ERR_MODULE_NOT_FOUND_EXTRA",
            "ERR_MODULE_NOT_FOUND"
        ));
        assert!(contains_term(
            "Error [ERR_MODULE_NOT_FOUND]: missing",
            "ERR_MODULE_NOT_FOUND"
        ));
        assert!(contains_term("ไทย E0382: moved", "E0382"));
        assert!(!contains_term("E03820", "E0382"));
        let unrelated = KnowledgeIndex::build(vec![document(
            "import",
            "Import and exports",
            "Use a dependency.",
            KnowledgeMetadata::default(),
        )]);
        assert!(unrelated.search("port").is_empty());
        let index = KnowledgeIndex::build(vec![document(
            "module",
            "Node modules",
            "Resolve ESM imports.",
            KnowledgeMetadata {
                error_code: Some("ERR_MODULE_NOT_FOUND".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            index.search("ERR_MODULE_NOT_FOUND cannot find package")[0].match_reason,
            "exact error code"
        );
    }

    #[test]
    fn complete_metadata_phrases_match_and_partial_phrases_do_not() {
        let index = KnowledgeIndex::build(vec![document(
            "phrase-fixture",
            "Import guide",
            "Check ESM imports.",
            KnowledgeMetadata {
                keywords: vec!["module resolution".into()],
                ..Default::default()
            },
        )]);
        assert_eq!(
            index.search("module resolution")[0].match_reason,
            "metadata match"
        );
        assert_eq!(index.search("module resolution")[0].matched_terms, 2);
        assert!(index.search("module").is_empty());
    }

    #[test]
    fn explicit_language_filters_weak_cross_language_hits_without_hiding_exact_codes() {
        let index = KnowledgeIndex::build(vec![
            document(
                "python",
                "Missing file",
                "missing file",
                KnowledgeMetadata {
                    language: Some("python".into()),
                    error_code: Some("ENOENT".into()),
                    ..Default::default()
                },
            ),
            document(
                "node",
                "Node missing file",
                "missing file",
                KnowledgeMetadata {
                    language: Some("javascript".into()),
                    ..Default::default()
                },
            ),
            document(
                "user",
                "Missing file",
                "missing file",
                KnowledgeMetadata::default(),
            ),
        ]);
        let results = index.search("Node missing file");
        assert!(results.iter().all(|r| r.document.metadata.id != "python"));
        assert!(results.iter().any(|r| r.document.metadata.id == "user"));
        assert_eq!(
            index.search("Node ENOENT")[0].document.metadata.id,
            "python"
        );
        assert_eq!(query_language("how to go to a directory"), None);
        assert_eq!(query_language("Go undefined identifier"), Some("go"));
        assert_eq!(query_language("Rust Python bridge"), None);
    }

    fn document(
        id: &str,
        title: &str,
        body: &str,
        metadata: KnowledgeMetadata,
    ) -> KnowledgeDocument {
        KnowledgeDocument {
            metadata: KnowledgeMetadata {
                id: id.to_owned(),
                ..metadata
            },
            title: title.to_owned(),
            body: body.to_owned(),
            path: format!("{id}.md"),
            source: "test".to_owned(),
            source_id: format!("test:{id}"),
            kind: "note".to_owned(),
            verification_status: "unverified".to_owned(),
            writable: false,
            effective: true,
            overridden_by: None,
        }
    }

    #[test]
    fn exact_error_code_dominates_and_is_reported() {
        let index = KnowledgeIndex::build(vec![
            document(
                "a",
                "Borrowing guide",
                "This guide discusses E0382 and moved values at length, E0382 again.",
                KnowledgeMetadata::default(),
            ),
            document(
                "b",
                "E0382 diagnostic",
                "Use of moved value.",
                KnowledgeMetadata {
                    error_code: Some("E0382".to_owned()),
                    ..Default::default()
                },
            ),
        ]);
        let results = index.search("e0382");
        assert_eq!(results.first().expect("result").document.metadata.id, "b");
        assert_eq!(
            results.first().expect("result").match_reason,
            "exact error code"
        );
        let lookup = index.lookup_error_code("E0382");
        assert_eq!(lookup.len(), 1);
        assert_eq!(lookup[0].metadata.id, "b");
    }

    #[test]
    fn python_failures_can_retrieve_the_generic_playbook_as_a_fallback() {
        let index = KnowledgeIndex::build(vec![document(
            "python-traceback-playbook",
            "Python traceback playbook",
            "Read the final exception and inspect the lowest application frame.",
            KnowledgeMetadata::default(),
        )]);

        let results = index.search("CustomWidgetError: frobnication failed in worker.py");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.metadata.id, "python-traceback-playbook");
        assert_eq!(results[0].match_reason, PYTHON_ERROR_FALLBACK_REASON);
    }

    #[test]
    fn rust_diagnostic_does_not_trigger_the_python_fallback() {
        let index = KnowledgeIndex::build(vec![document(
            "python-traceback-playbook",
            "Python traceback playbook",
            "Read the final exception and inspect the lowest application frame.",
            KnowledgeMetadata::default(),
        )]);

        assert!(index.search("error[E0308]: mismatched types").is_empty());
    }

    #[test]
    fn python_fallback_requires_failure_context_and_preserves_strong_matches() {
        for query in [
            "pipeline failed",
            "copy.py tutorial",
            "Python tutorial",
            "JavaScript TypeError: undefined",
            "แก้ pipeline อย่างไร",
        ] {
            assert!(!looks_like_python_failure(&query.to_lowercase()), "{query}");
        }
        for query in [
            "CustomError in worker.py",
            "Python ข้อผิดพลาดแปลก",
            "ไพทอน ผิดพลาด",
            "ModuleNotFoundError: missing",
        ] {
            assert!(looks_like_python_failure(&query.to_lowercase()), "{query}");
        }
        let index = KnowledgeIndex::build(vec![document(
            "python-traceback-playbook",
            "Python unknown failure",
            "Inspect the traceback.",
            KnowledgeMetadata {
                error_code: Some("CustomError".into()),
                ..Default::default()
            },
        )]);
        let results = index.search("CustomError in worker.py");
        assert_eq!(results[0].match_reason, "exact error code");
    }

    #[test]
    fn metadata_matches_rank_above_plain_keyword_hits() {
        let index = KnowledgeIndex::build(vec![
            document(
                "body-only",
                "Unrelated title",
                "merge conflict markers appear once here",
                KnowledgeMetadata::default(),
            ),
            document(
                "tagged",
                "Unrelated title too",
                "No terms here.",
                KnowledgeMetadata {
                    tags: vec!["merge".to_owned()],
                    ..Default::default()
                },
            ),
        ]);
        let results = index.search("merge");
        assert_eq!(
            results.first().expect("result").document.metadata.id,
            "tagged"
        );
        assert_eq!(
            results.first().expect("result").match_reason,
            "metadata match"
        );
    }

    #[test]
    fn body_term_frequency_breaks_ties() {
        let index = KnowledgeIndex::build(vec![
            document(
                "sparse",
                "Cache guide",
                "cache eviction",
                KnowledgeMetadata::default(),
            ),
            document(
                "rich",
                "Cache guide two",
                "cache cache cache cache cache cache cache",
                KnowledgeMetadata::default(),
            ),
        ]);
        let results = index.search("cache");
        assert_eq!(results[0].document.metadata.id, "rich");
        assert!(results[0].score > results[1].score);
    }

    #[test]
    fn empty_query_returns_no_results() {
        let index =
            KnowledgeIndex::build(vec![document("a", "T", "B", KnowledgeMetadata::default())]);
        assert!(index.search("").is_empty());
        assert!(index.search("   ").is_empty());
    }

    #[test]
    fn bilingual_document_uses_the_requested_language() {
        let body = "<!-- lbc:en -->\n# Port conflict\n\nThe port is already in use.\n\n<!-- lbc:th -->\n# พอร์ตชน\n\nพอร์ตนี้ถูกใช้งานอยู่แล้ว";
        let index = KnowledgeIndex::build(vec![document(
            "port",
            "Port conflict",
            body,
            KnowledgeMetadata {
                title_th: Some("พอร์ตถูกใช้งานอยู่แล้ว".to_owned()),
                keywords: vec!["port".to_owned(), "พอร์ต".to_owned()],
                ..Default::default()
            },
        )]);

        let english = index.search_with_language("port", "en");
        assert_eq!(english[0].title, "Port conflict");
        assert!(english[0].excerpt.contains("already in use"));
        assert!(!english[0].excerpt.contains("พอร์ต"));

        let thai = index.search_with_language("พอร์ต", "th");
        assert_eq!(thai[0].title, "พอร์ตถูกใช้งานอยู่แล้ว");
        assert!(thai[0].excerpt.contains("ถูกใช้งาน"));
        assert!(!thai[0].excerpt.contains("already in use"));
    }

    #[test]
    fn thai_titles_hyphenated_tags_and_compound_underscore_identifiers_improve_recall() {
        let index = KnowledgeIndex::build(vec![
            document(
                "thai-title",
                "Detached HEAD",
                "HEAD is detached.",
                KnowledgeMetadata {
                    title_th: Some("ไม่พบสาขาที่กำลังทำงาน".to_owned()),
                    ..Default::default()
                },
            ),
            document(
                "hyphen-tag",
                "Module cycle",
                "Break the cycle.",
                KnowledgeMetadata {
                    tags: vec!["circular-import".to_owned()],
                    ..Default::default()
                },
            ),
            document(
                "snake-body",
                "Worker status",
                "Inspect task_queue before retrying.",
                KnowledgeMetadata::default(),
            ),
        ]);

        let thai_results = index.search("ไม่พบสาขาที่กำลังทำงาน");
        assert_eq!(thai_results[0].document.metadata.id, "thai-title");
        assert_eq!(thai_results[0].match_reason, "title match");

        let hyphen_results = index.search("circular import");
        assert_eq!(hyphen_results[0].document.metadata.id, "hyphen-tag");
        assert!(
            index
                .search("import")
                .iter()
                .all(|r| r.document.metadata.id != "hyphen-tag")
        );

        let snake_results = index.search("task_queue retrying");
        assert_eq!(snake_results[0].document.metadata.id, "snake-body");
        assert_eq!(snake_results[0].matched_terms, 3);
    }

    #[test]
    fn language_indexing_deduplicated_metadata_singular_stemming_and_idf_tiebreak() {
        let index = KnowledgeIndex::build(vec![
            document(
                "lang-note",
                "Lifetime closure guide",
                "Move values carefully.",
                KnowledgeMetadata {
                    language: Some("rust".to_owned()),
                    ..Default::default()
                },
            ),
            document(
                "stuffed",
                "Common guide",
                "common text",
                KnowledgeMetadata {
                    tags: vec!["common".into()],
                    keywords: vec!["common".into()],
                    category: Some("common".into()),
                    tool: Some("common".into()),
                    ..Default::default()
                },
            ),
            document(
                "two-terms",
                "Common rareterm",
                "Handles common and rareterm together.",
                KnowledgeMetadata {
                    tags: vec!["common".into(), "rareterm".into()],
                    ..Default::default()
                },
            ),
            document(
                "container-doc",
                "Docker container",
                "Restart the docker container safely.",
                KnowledgeMetadata {
                    language: Some("docker".to_owned()),
                    tags: vec!["container".into()],
                    ..Default::default()
                },
            ),
        ]);

        let lang_results = index.search("Rust lifetime closure");
        assert_eq!(lang_results[0].document.metadata.id, "lang-note");
        assert_eq!(lang_results[0].matched_terms, 3);

        let dedup_results = index.search("common rareterm");
        assert_eq!(dedup_results[0].document.metadata.id, "two-terms");

        let stem_results = index.search("Why should my docker containers restart?");
        assert_eq!(stem_results[0].document.metadata.id, "container-doc");
        assert_eq!(stem_results[0].matched_terms, stem_results[0].query_terms);
    }
}
