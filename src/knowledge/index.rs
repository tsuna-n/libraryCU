use std::{cmp::Reverse, collections::HashMap};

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
const PROJECT_CONTEXT_WEIGHT: u32 = 15;
const ENGLISH_MARKER: &str = "<!-- lbc:en -->";
const THAI_MARKER: &str = "<!-- lbc:th -->";
pub const PYTHON_ERROR_FALLBACK_REASON: &str = "python error fallback";

#[derive(Default)]
struct TermPosting {
    doc_idx: usize,
    title_hits: u32,
    body_hits: u32,
}

pub(super) struct Fields {
    pub source_id: String,
    pub id: String,
    pub code: Option<String>,
    pub title: String,
    pub body: String,
    pub keywords: Vec<String>,
    pub phrases: Vec<String>,
    pub tool: Option<String>,
    pub language: Option<String>,
}

impl Fields {
    fn new(document: &KnowledgeDocument) -> Self {
        let meta = &document.metadata;
        let keywords: Vec<_> = meta
            .keywords
            .iter()
            .chain(&meta.tags)
            .map(|v| v.to_lowercase())
            .collect();
        let mut phrases: Vec<_> = keywords
            .iter()
            .filter(|v| v.contains(' ') || v.chars().any(is_thai))
            .cloned()
            .collect();
        // Source titles often prefix the symptom with the tool and append
        // a parenthesized code. Keep the original title for exact scoring.
        let title = document.title.to_lowercase();
        let symptom = title
            .split_once(" - ")
            .map_or("", |(_, s)| s)
            .split(" (")
            .next()
            .unwrap_or_default()
            .trim();
        if distinctive(symptom) && !phrases.iter().any(|v| v == symptom) {
            phrases.push(symptom.to_owned());
        }
        for keyword in &keywords {
            if keyword.matches('-').count() >= 2 {
                let phrase = keyword.replace('-', " ");
                if distinctive(&phrase) && !phrases.contains(&phrase) {
                    phrases.push(phrase);
                }
            }
        }
        Self {
            source_id: document.source_id.to_lowercase(),
            id: meta.id.to_lowercase(),
            code: meta.error_code.as_deref().map(str::to_lowercase),
            title,
            body: document.body.to_lowercase(),
            keywords,
            phrases,
            tool: meta.tool.as_deref().map(str::to_lowercase),
            language: meta.language.as_deref().map(str::to_lowercase),
        }
    }

    fn family(&self) -> Option<&'static str> {
        self.language
            .as_deref()
            .and_then(language_family)
            .or_else(|| self.tool.as_deref().and_then(language_family))
    }

    pub fn matches_id(&self, query: &str) -> bool {
        contains_identifier(query, &self.source_id) || query == self.id
    }
}

// Split lower-to-upper and acronym-to-word boundaries (HTTPServer).
fn split_symbol(word: &str, mut emit: impl FnMut(&str)) {
    if word.eq_ignore_ascii_case("javascript")
        || word.eq_ignore_ascii_case("typescript")
        || word.ends_with("Error")
        || word.ends_with("Exception")
    {
        emit(word);
        return;
    }
    let bytes = word.as_bytes();
    let mut start = 0;
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_uppercase()
            && (bytes[i - 1].is_ascii_lowercase()
                || (bytes[i - 1].is_ascii_uppercase()
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase)))
        {
            emit(&word[start..i]);
            start = i;
        }
    }
    emit(&word[start..]);
}

impl TermPosting {
    fn record(list: &mut Vec<Self>, doc_idx: usize, title: bool) {
        if list.last().is_none_or(|p| p.doc_idx != doc_idx) {
            list.push(Self {
                doc_idx,
                ..Default::default()
            });
        }
        if let Some(p) = list.last_mut() {
            if title {
                p.title_hits += 1;
            } else {
                p.body_hits += 1;
            }
        }
    }
}

// Both backends visit exactly the same terms, including whole symbols and parts.
fn visit_terms(text: &str, mut emit: impl FnMut(&str)) {
    let mut add = |term: &str| {
        if term.len() >= 2 && (term.is_ascii() || !term.chars().any(is_thai)) {
            emit(term);
        }
    };
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        if word.len() < 2 {
            continue;
        }
        add(word);
        split_symbol(word, |part| {
            if part != word {
                add(part)
            }
        });
    }
}

type Postings = HashMap<String, Vec<TermPosting>>;

// Find candidate words in the already folded text, then use the original
// spelling to verify whole-word and camel-case boundaries. Consume each
// candidate word once, including repeated and overlapping substrings.
fn count_hits(original: &str, folded: &str, key: &str, limit: u32) -> u32 {
    let mut hits = 0;
    let mut offset = 0;
    while let Some(relative) = folded[offset..].find(key) {
        let at = offset + relative;
        let start = original[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_alphanumeric())
            .map_or(0, |(i, c)| i + c.len_utf8());
        let end = original[at..]
            .find(|c: char| !c.is_alphanumeric())
            .map_or(original.len(), |n| at + n);
        let word = &original[start..end];
        if word.eq_ignore_ascii_case(key) {
            hits += 1;
        } else {
            split_symbol(word, |part| {
                hits += u32::from(part.eq_ignore_ascii_case(key))
            });
        }
        if hits >= limit {
            break;
        }
        offset = end;
    }
    hits
}

fn query_postings(
    documents: &[KnowledgeDocument],
    fields: &[Fields],
    terms: &[String],
) -> Postings {
    let mut wanted: Postings = terms
        .iter()
        .filter(|t| !t.chars().any(is_thai))
        .map(|term| (term.clone(), Vec::new()))
        .collect();
    if wanted.is_empty() {
        return wanted;
    }
    let direct = wanted.len() <= 32 && wanted.keys().all(|key| key.is_ascii());
    for (position, (doc, field)) in documents.iter().zip(fields).enumerate() {
        for (text, folded, title) in [
            (&doc.title, &field.title, true),
            (&doc.body, &field.body, false),
        ] {
            // Non-ASCII case conversion can change byte offsets. Long queries
            // also benefit from a single pass through the text.
            if direct && text.eq_ignore_ascii_case(folded) {
                for (term, list) in &mut wanted {
                    // Fast substring rejection avoids boundary walks on misses.
                    if !folded.contains(term.as_str()) {
                        continue;
                    }
                    for _ in
                        0..count_hits(text, folded, term, if title { 1 } else { MAX_BODY_HITS })
                    {
                        TermPosting::record(list, position, title);
                    }
                }
            } else {
                visit_terms(text, |term| {
                    if let Some(list) = wanted.get_mut(&term.to_lowercase()) {
                        TermPosting::record(list, position, title);
                    }
                });
            }
        }
    }
    wanted
}

/// Precomputed lookup structures over the knowledge store.
///
/// Building the index normalizes keys once so repeated searches avoid
/// re-lowering every document field on every query.
pub struct KnowledgeIndex {
    documents: Vec<KnowledgeDocument>,
    by_error_code: HashMap<String, Vec<usize>>,
    by_tag: HashMap<String, Vec<usize>>,
    by_keyword: HashMap<String, Vec<usize>>,
    by_category: HashMap<String, Vec<usize>>,
    by_tool: HashMap<String, Vec<usize>>,
    fields: Vec<Fields>,
    postings: Option<Postings>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    #[serde(skip_serializing)]
    pub document: KnowledgeDocument,
    #[serde(skip)]
    doc_idx: usize,
    #[serde(skip)]
    pub(super) complete_symptom: bool,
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
        let mut index = Self::metadata_index(documents, false);
        let mut postings = Postings::new();
        for (position, doc) in index.documents.iter().enumerate() {
            for (text, title) in [(&doc.title, true), (&doc.body, false)] {
                visit_terms(text, |term| {
                    TermPosting::record(
                        postings.entry(term.to_lowercase()).or_default(),
                        position,
                        title,
                    )
                });
            }
        }
        index.postings = Some(postings);
        index
    }

    pub(super) fn metadata_index(documents: Vec<KnowledgeDocument>, ascii_only: bool) -> Self {
        let count = documents.len();
        let mut index = Self {
            documents,
            by_error_code: HashMap::new(),
            by_tag: HashMap::new(),
            by_keyword: HashMap::new(),
            by_category: HashMap::new(),
            by_tool: HashMap::new(),
            fields: Vec::with_capacity(count),
            postings: None,
        };
        for (position, document) in index.documents.iter().enumerate() {
            let metadata = &document.metadata;
            if let Some(code) = metadata.error_code.as_deref() {
                index
                    .by_error_code
                    .entry(code.to_lowercase())
                    .or_default()
                    .push(position);
            }
            for tag in &metadata.tags {
                add_lookup_value(&mut index.by_tag, tag, position, ascii_only);
            }
            if let Some(framework) = &metadata.framework {
                add_lookup_value(&mut index.by_tag, framework, position, ascii_only);
            }
            for keyword in &metadata.keywords {
                add_lookup_value(&mut index.by_keyword, keyword, position, ascii_only);
            }
            if let Some(category) = metadata.category.as_deref() {
                add_lookup_value(&mut index.by_category, category, position, ascii_only);
            }
            if let Some(tool) = metadata.tool.as_deref() {
                add_lookup_value(&mut index.by_tool, tool, position, ascii_only);
            }
            index.fields.push(Fields::new(document));
        }
        index
    }

    pub fn len(&self) -> usize {
        self.documents.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    /// Exact error-code lookup, the strongest retrieval signal.
    pub fn lookup_error_code(&self, code: &str) -> Vec<&KnowledgeDocument> {
        self.by_error_code
            .get(&code.trim().to_lowercase())
            .map(|positions| {
                positions
                    .iter()
                    .map(|&position| &self.documents[position])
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
        self.fields.iter().any(|f| f.matches_id(&query))
    }

    pub(super) fn fields(&self, result: &SearchResult) -> &Fields {
        &self.fields[result.doc_idx]
    }

    pub fn search_with_language(&self, query: &str, language: &str) -> Vec<SearchResult> {
        self.search_with_context(query, language, None, false, |_, _, results| results)
    }

    pub(super) fn search_with_project(
        &self,
        query: &str,
        language: &str,
        project: &crate::scanner::ProjectInfo,
        diagnostic: bool,
        select: impl FnOnce(&KnowledgeIndex, &str, Vec<SearchResult>) -> Vec<SearchResult>,
    ) -> Vec<SearchResult> {
        self.search_with_context(query, language, Some(project), diagnostic, select)
    }

    fn search_with_context(
        &self,
        query: &str,
        language: &str,
        project: Option<&crate::scanner::ProjectInfo>,
        diagnostic: bool,
        select: impl FnOnce(&KnowledgeIndex, &str, Vec<SearchResult>) -> Vec<SearchResult>,
    ) -> Vec<SearchResult> {
        let normalized = query.trim().to_lowercase();
        if normalized.is_empty() {
            return Vec::new();
        }
        // A compiler's unknown variable is a single piece of log noise.
        // Splitting it penalizes coverage and broadens exception names to "error".
        let terms =
            if diagnostic || normalized.contains("error:") || normalized.contains("exception:") {
                query_terms(&normalized)
            } else {
                symbol_query_terms(query, &normalized)
            };
        let query_language = query_language(query);
        // Do not infer a missing member from a shared namespace alone.
        let single_symbol = terms.len() > 1
            && normalized
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':'))
            && !normalized.chars().any(is_thai);

        let mut scores = vec![0u32; self.documents.len()];
        let mut matched_terms = vec![vec![false; terms.len()]; self.documents.len()];
        let mut reasons = vec!["keyword match"; self.documents.len()];
        let mut best_signal = vec![0u32; self.documents.len()];
        let mut phrase_lengths = vec![0usize; self.documents.len()];
        let mut query_phrases = Vec::new();

        // `signal` orders which match is reported: the strongest signal seen wins.
        let mut credit = |position: usize, score: u32, signal: u32, reason: &'static str| {
            scores[position] += score;
            if signal > best_signal[position] {
                best_signal[position] = signal;
                reasons[position] = reason;
            }
        };

        for (code, positions) in &self.by_error_code {
            if contains_term(&normalized, code) {
                for &position in positions {
                    credit(position, CODE_WEIGHT, CODE_WEIGHT, "exact error code");
                }
            }
        }
        for (position, fields) in self.fields.iter().enumerate() {
            if fields.matches_id(&normalized) {
                credit(
                    position,
                    IDENTIFIER_WEIGHT,
                    IDENTIFIER_WEIGHT,
                    "exact identifier",
                );
                for (index, term) in terms.iter().enumerate() {
                    if contains_term(&fields.source_id, term) {
                        matched_terms[position][index] = true;
                    }
                }
            }
            if contains_term(&fields.title, &normalized) {
                credit(position, TITLE_WEIGHT, TITLE_WEIGHT, "title match");
            }
        }
        let transient;
        let postings = match &self.postings {
            Some(full) => full,
            None => {
                transient = query_postings(&self.documents, &self.fields, &terms);
                &transient
            }
        };
        let mut rarity = vec![0u32; self.len()];
        let mut touched = Vec::new();
        for (term_index, key) in terms.iter().enumerate() {
            touched.clear();
            let mut hit = |position: usize, title_hits: u32, body_hits: u32| {
                if title_hits > 0 || body_hits > 0 {
                    touched.push(position);
                    matched_terms[position][term_index] = true;
                    let title = if title_hits > 0 { TERM_TITLE_WEIGHT } else { 0 };
                    credit(
                        position,
                        title + TERM_BODY_WEIGHT * body_hits.min(MAX_BODY_HITS),
                        TERM_TITLE_WEIGHT,
                        "keyword match",
                    );
                }
            };
            if key.chars().any(is_thai) {
                // Thai fragments match inside unsegmented text.
                for (i, f) in self.fields.iter().enumerate() {
                    hit(
                        i,
                        contains_term(&f.title, key) as u32,
                        term_matches(&f.body, key)
                            .take(MAX_BODY_HITS as usize)
                            .count() as u32,
                    );
                }
            } else if let Some(list) = postings.get(key) {
                for p in list {
                    hit(p.doc_idx, p.title_hits, p.body_hits);
                }
            }
            for positions in [
                self.by_tag.get(key),
                self.by_keyword.get(key),
                self.by_category.get(key),
                self.by_tool.get(key),
            ]
            .into_iter()
            .flatten()
            {
                for &position in positions {
                    if !matched_terms[position][term_index] {
                        touched.push(position);
                    }
                    matched_terms[position][term_index] = true;
                    credit(position, METADATA_WEIGHT, METADATA_WEIGHT, "metadata match");
                }
            }
            // Integer inverse document frequency. The strongest rare term
            // adds at most 9 points, below one source tier.
            if !touched.is_empty() {
                let bonus = (9 * (self.len() - touched.len()) / self.len()) as u32;
                for &i in &touched {
                    rarity[i] = rarity[i].max(bonus);
                }
            }
        }

        // Multiword metadata requires the complete phrase.
        for (position, fields) in self.fields.iter().enumerate() {
            for phrase in &fields.phrases {
                if contains_term(&normalized, phrase) {
                    phrase_lengths[position] = phrase_lengths[position].max(phrase.chars().count());
                    credit(position, METADATA_WEIGHT, METADATA_WEIGHT, "metadata match");
                    for (index, term) in terms.iter().enumerate() {
                        if contains_term(phrase, term) {
                            matched_terms[position][index] = true;
                        }
                    }
                    query_phrases.push(phrase.as_str());
                }
            }
        }

        let mut symptom = vec![false; self.len()];
        let mut variants = vec![0; self.len()];
        query_phrases.sort();
        query_phrases.dedup();
        for (position, hits) in matched_terms.iter().enumerate() {
            if single_symbol && best_signal[position] < TITLE_WEIGHT && !hits.iter().all(|hit| *hit)
            {
                scores[position] = 0;
                continue;
            }
            if scores[position] == 0 {
                continue;
            }
            let fields = &self.fields[position];
            let exact = hits.iter().filter(|hit| **hit).count();
            if exact >= 2
                && exact * 3 < terms.len() * 2
                && ((distinctive(&fields.title) && contains_term(&normalized, &fields.title))
                    || (fields.body.contains("## problem\n")
                        && fields
                            .body
                            .split_once("## problem\n")
                            .is_some_and(|(_, body)| {
                                let problem = body
                                    .trim_start()
                                    .lines()
                                    .next()
                                    .unwrap_or_default()
                                    .trim_matches('`');
                                distinctive(problem) && contains_term(&normalized, problem)
                            })))
            {
                symptom[position] = true;
            }
            if !diagnostic
                && !single_symbol
                && exact >= 2
                && exact * 3 < terms.len() * 2
                && terms.len() <= 16
                && best_signal[position] < TITLE_WEIGHT
            {
                variants[position] = terms
                    .iter()
                    .zip(hits)
                    .filter(|(term, hit)| !**hit && has_variant(fields, term))
                    .count();
            }
            scores[position] +=
                variants[position] as u32 * 5 + rarity[position] + exact as u32 * 25;
            // The same symptom in ordinary Markdown carries the same phrase signal.
            for phrase in &query_phrases {
                if fields.phrases.iter().any(|v| v == phrase)
                    || contains_term(&fields.title, phrase)
                    || (fields.body.contains(phrase) && contains_term(&fields.body, phrase))
                {
                    phrase_lengths[position] = phrase_lengths[position].max(phrase.chars().count());
                    symptom[position] |= distinctive(phrase);
                }
            }
        }

        if looks_like_python_failure(&normalized) {
            for (position, document) in self.documents.iter().enumerate() {
                if document.metadata.id == "python-traceback-playbook"
                    && !matches!(reasons[position], "exact error code" | "title match")
                    && (terms.is_empty()
                        || matched_terms[position].iter().filter(|hit| **hit).count() * 3
                            < terms.len() * 2)
                {
                    scores[position] = scores[position].max(1);
                    reasons[position] = PYTHON_ERROR_FALLBACK_REASON;
                }
            }
        }

        // An explicit language is useful context for weak lexical matches.
        // Exact error codes still take priority, and unclassified user notes remain eligible.
        if let Some(language) = query_language {
            for (position, fields) in self.fields.iter().enumerate() {
                if scores[position] > 0
                    && best_signal[position] < IDENTIFIER_WEIGHT
                    && let Some(other) = fields.family()
                    && language != other
                {
                    scores[position] = 0;
                }
            }
        }

        let mut results: Vec<SearchResult> = self
            .documents
            .iter()
            .enumerate()
            .filter(|(position, _)| scores[*position] > 0)
            .map(|(position, document)| {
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
                SearchResult {
                    doc_idx: position,
                    complete_symptom: symptom[position],
                    source_id: localized.source_id.clone(),
                    title: localized.title.clone(),
                    kind: localized.kind.clone(),
                    verification_status: localized.verification_status.clone(),
                    source_locator: localized.path.clone(),
                    score: scores[position] + source_weight(&document.source),
                    match_reason: reasons[position].to_owned(),
                    ranking_reasons: {
                        let mut context = vec![reasons[position].to_owned()];
                        if symptom[position] {
                            context.push("complete symptom phrase".into());
                        }
                        if variants[position] > 0 {
                            context.push("word variants".into());
                        }
                        if source_weight(&document.source) > 0 {
                            context.push(format!("source preference: {}", document.source));
                        }
                        if let Some(language) = query_language
                            && document
                                .metadata
                                .language
                                .as_deref()
                                .and_then(language_family)
                                == Some(language)
                        {
                            context.push("same language".to_owned());
                        }
                        context
                    },
                    document: localized,
                    excerpt: String::new(),
                    matched_terms: matched_terms[position].iter().filter(|hit| **hit).count()
                        + variants[position],
                    query_terms: terms.len(),
                }
            })
            .collect();
        // A shared error code is ambiguous only if a compatible alternative exists.
        if let Some(language) = query_language {
            let family = |r: &SearchResult| self.fields(r).family();
            if results
                .iter()
                .any(|r| super::retrieval::is_adequate(r) && family(r) == Some(language))
            {
                let shared_codes: Vec<_> = results
                    .iter()
                    .filter(|r| family(r) == Some(language) && r.match_reason == "exact error code")
                    .filter_map(|r| self.fields(r).code.as_deref())
                    .collect();
                results.retain(|r| {
                    (r.match_reason == "exact error code"
                        && !self
                            .fields(r)
                            .code
                            .as_deref()
                            .is_some_and(|code| shared_codes.contains(&code)))
                        || self.fields(r).matches_id(&normalized)
                        || family(r).is_none_or(|other| other == language)
                });
            }
        }
        if let Some(project) = project {
            for result in results
                .iter_mut()
                .filter(|result| super::retrieval::is_adequate(result))
            {
                let metadata = &result.document.metadata;
                if let Some(language) = &metadata.language
                    && let Some(detected) = project.languages.iter().find(|detected| {
                        language.eq_ignore_ascii_case(detected)
                            || language_family(language)
                                .is_some_and(|family| language_family(detected) == Some(family))
                    })
                {
                    result
                        .ranking_reasons
                        .push(format!("project language: {detected}"));
                }
                if let Some(tool) = &metadata.tool
                    && let Some(detected) = project
                        .build_systems
                        .iter()
                        .chain(&project.containers)
                        .find(|detected| tool.eq_ignore_ascii_case(detected))
                {
                    result
                        .ranking_reasons
                        .push(format!("project tool: {detected}"));
                }
                if let Some(framework) = &metadata.framework
                    && let Some(detected) = project
                        .frameworks
                        .iter()
                        .find(|detected| framework.eq_ignore_ascii_case(detected))
                {
                    result
                        .ranking_reasons
                        .push(format!("project framework: {detected}"));
                }
                result.score += project_context_weight(result);
            }
        }
        results.sort_by(|left, right| {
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
                        source_weight(&right.document.source)
                            .cmp(&source_weight(&left.document.source))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| {
                    (right.match_reason == "title match").cmp(&(left.match_reason == "title match"))
                })
                .then_with(|| phrase_lengths[right.doc_idx].cmp(&phrase_lengths[left.doc_idx]))
                .then_with(|| right.score.cmp(&left.score))
                .then_with(|| {
                    source_weight(&right.document.source).cmp(&source_weight(&left.document.source))
                })
                .then_with(|| {
                    right
                        .document
                        .evidence_rank()
                        .cmp(&left.document.evidence_rank())
                })
                .then_with(|| left.document.title.cmp(&right.document.title))
                .then_with(|| left.source_id.cmp(&right.source_id))
                .then_with(|| left.source_locator.cmp(&right.source_locator))
        });
        let mut results = select(self, &normalized, results);
        for result in &mut results {
            let code = result
                .document
                .metadata
                .error_code
                .as_deref()
                .filter(|_| result.match_reason == "exact error code");
            result.excerpt = make_excerpt(&result.document.body, &terms, code);
        }
        results
    }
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

pub(super) fn project_context_weight(result: &SearchResult) -> u32 {
    result
        .ranking_reasons
        .iter()
        .filter(|reason| reason.starts_with("project "))
        .count() as u32
        * PROJECT_CONTEXT_WEIGHT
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

fn add_lookup_value(
    map: &mut HashMap<String, Vec<usize>>,
    value: &str,
    position: usize,
    ascii_only: bool,
) {
    let normalized = value.to_lowercase();
    // Purely non-ASCII metadata (including Thai trigrams) cannot supply
    // lexical terms to an ASCII query. Phrase matching uses Fields separately.
    if ascii_only && !normalized.bytes().any(|c| c.is_ascii_alphanumeric()) {
        return;
    }
    map.entry(normalized.clone()).or_default().push(position);
    if value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return;
    }
    if !value.contains(char::is_whitespace) && !normalized.chars().any(is_thai) {
        for part in symbol_query_terms(value, &normalized) {
            if part != normalized {
                map.entry(part).or_default().push(position);
            }
        }
    }
    if normalized.chars().any(is_thai) {
        for fragment in query_terms(&normalized) {
            if fragment != normalized {
                map.entry(fragment).or_default().push(position);
            }
        }
    }
}

fn symbol_query_terms(query: &str, normalized: &str) -> Vec<String> {
    if !query.bytes().any(|c| c.is_ascii_uppercase()) {
        return query_terms(normalized);
    }
    let mut expanded = String::new();
    for word in query.split(|c: char| !c.is_alphanumeric() && !is_thai(c)) {
        split_symbol(word, |part| {
            expanded.push_str(part);
            expanded.push(' ');
        });
    }
    query_terms(&expanded.to_lowercase())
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
        } else {
            if !terms.iter().any(|existing| existing == term) {
                terms.push(term.to_owned());
            }
        }
    }
    terms
}

pub(crate) fn contains_term(text: &str, term: &str) -> bool {
    term_matches(text, term).next().is_some()
}

fn distinctive(phrase: &str) -> bool {
    phrase.len() >= 9
        && phrase
            .split_whitespace()
            .filter(|w| {
                w.len() >= 3
                    && !is_stopword(w)
                    && !matches!(*w, "error" | "failed" | "cannot" | "not" | "when")
            })
            .take(2)
            .count()
            >= 2
}

// Only regular inflections of sufficiently long alphabetic words qualify.
// Match both sides at word boundaries, never a prefix of an identifier.
fn stem(word: &str) -> Option<&str> {
    if word.len() < 5 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    for suffix in ["ing", "ed", "er", "s", "e"] {
        if let Some(base) = word.strip_suffix(suffix)
            && base.len() >= 5
        {
            return Some(base);
        }
    }
    Some(word)
}

fn has_variant(fields: &Fields, word: &str) -> bool {
    let Some(root) = stem(word) else { return false };
    let matches = |text: &str| {
        text.match_indices(root).any(|(start, _)| {
            if text[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                return false;
            }
            let token = text[start..]
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            token != word && stem(token) == Some(root)
        })
    };
    matches(&fields.title)
        || fields.keywords.iter().any(|v| matches(v))
        || (fields.body.contains(root) && matches(&fields.body))
}

fn language_family(value: &str) -> Option<&'static str> {
    [
        "rust",
        "rustc",
        "cargo",
        "python",
        "pytest",
        "pip",
        "fastapi",
        "uvicorn",
        "pydantic",
        "docker",
        "git",
        "linux",
        "kubernetes",
        "k8s",
        "mysql",
        "mongodb",
        "nginx",
        "ruby",
        "php",
        "dotnet",
        "kotlin",
        "swift",
        "redis",
        "postgresql",
        "java",
        "graphql",
        "ไพทอน",
        "typescript",
        "javascript",
        "node",
        "nodejs",
        "node.js",
        "go",
    ]
    .into_iter()
    .find(|name| value.eq_ignore_ascii_case(name))
    .map(|name| match name {
        "rust" | "rustc" | "cargo" => "rust",
        "python" | "pytest" | "ไพทอน" | "pip" | "fastapi" | "uvicorn" | "pydantic" => {
            "python"
        }
        "node" | "nodejs" | "node.js" | "typescript" | "javascript" => "javascript",
        "k8s" => "kubernetes",
        _ => name,
    })
}

fn query_language(query: &str) -> Option<&'static str> {
    // A container command can name another runtime as its image argument.
    let mut words = query.split_whitespace();
    if matches!(words.next(), Some("docker" | "podman"))
        && matches!(
            words.next(),
            Some("run" | "compose" | "exec" | "build" | "pull")
        )
    {
        return Some("docker");
    }
    let mut language = None;
    for word in query.split(|c: char| !c.is_alphanumeric()) {
        // Lowercase 'go' is also an ordinary English verb.
        if word == "go" {
            continue;
        }
        if let Some(found) = language_family(word) {
            if language.is_some_and(|previous| previous != found) {
                return None;
            }
            language = Some(found);
        }
    }
    language
}

pub(super) fn term_matches<'a>(
    text: &'a str,
    term: &'a str,
) -> impl Iterator<Item = (usize, &'a str)> {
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
    for prefix in ["แก้ปัญหา", "วิธีแก้", "ช่วยแก้"] {
        if let Some(rest) = term.strip_prefix(prefix) {
            term = rest;
            break;
        }
    }
    for suffix in ["อย่างไร", "ยังไง", "สองครั้ง", "อยู่แล้ว", "แบบ", "ครั้ง"]
    {
        if let Some(rest) = term.strip_suffix(suffix) {
            term = rest;
            break;
        }
    }
    term
}

fn is_thai(character: char) -> bool {
    ('\u{0E00}'..='\u{0E7F}').contains(&character)
}

fn is_stopword(term: &str) -> bool {
    matches!(
        term,
        "a" | "an"
            | "and"
            | "are"
            | "do"
            | "does"
            | "for"
            | "how"
            | "i"
            | "in"
            | "is"
            | "it"
            | "of"
            | "on"
            | "or"
            | "the"
            | "this"
            | "to"
            | "what"
            | "with"
            | "work"
            | "works"
            | "keeps"
            | "แบบ"
            | "ครั้ง"
            | "สองครั้ง"
            | "ที่"
            | "ของ"
            | "ใน"
            | "กับ"
            | "ได้"
            | "เป็น"
            | "ให้"
            | "หรือ"
            | "และ"
            | "อยู่แล้ว"
            | "แก้ปัญหา"
            | "แก้"
            | "ปัญหา"
            | "วิธี"
            | "อย่างไร"
            | "ยังไง"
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
    let redacted = crate::security::redact_sensitive(body);
    let body = redacted.as_str();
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
}
