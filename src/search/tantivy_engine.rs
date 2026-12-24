use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{Query, QueryParser, QueryParserError};
use tantivy::schema::*;
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::{
    LowerCaser, TextAnalyzer, Token, TokenStream, Tokenizer, WhitespaceTokenizer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

#[derive(Serialize, Deserialize, Debug)]
pub struct SearchResult {
    pub path: String,
    pub line_count: usize,
    pub score: f32,
    /// Plain-text snippet fragment (no HTML, no ANSI).
    pub snippet: Option<String>,
    /// Byte ranges into `snippet` that match the query. Callers apply emphasis
    /// at print time; the engine never embeds escape sequences or HTML.
    pub highlight_ranges: Option<Vec<(usize, usize)>>,
    pub line_number: Option<usize>,
}

/// Max plain-snippet bytes kept after our own truncation arithmetic.
/// Mid-identifier trim (0298) walks back after this cap; do not raise Tantivy
/// `set_max_num_chars` as a substitute.
const SNIPPET_MAX_BYTES: usize = 240;

/// Repo-relative search path for JSON (and newly stored FTS keys).
pub(crate) fn normalize_search_path(path: &str) -> String {
    path.replace('\\', "/")
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Walk back a truncated snippet so it does not end mid-identifier.
///
/// `idx` is where the raw Tantivy fragment was found in `full`. `fragment` is
/// already char-boundary truncated. Walk-back runs only when the next char in
/// `full` continues an identifier. Empty walk-back keeps `fragment`.
pub(crate) fn trim_mid_identifier(fragment: &str, full: &str, idx: usize) -> String {
    let next = full
        .get(idx.saturating_add(fragment.len())..)
        .and_then(|s| s.chars().next());
    let last = fragment.chars().next_back();
    let cut = last.is_some_and(is_ident_continue) && next.is_some_and(is_ident_continue);
    if !cut {
        return fragment.to_string();
    }
    let mut end = fragment.len();
    while end > 0 {
        let Some(c) = fragment[..end].chars().next_back() else {
            break;
        };
        if !is_ident_continue(c) {
            break;
        }
        end -= c.len_utf8();
    }
    let trimmed = fragment[..end].trim_end();
    if trimmed.is_empty() {
        fragment.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Plain fragment plus byte highlight ranges into that fragment.
struct BuiltSnippet {
    fragment: String,
    /// Inclusive-start exclusive-end byte ranges into `fragment`.
    ranges: Vec<(usize, usize)>,
    line_number: Option<usize>,
}

/// Truncate `s` to at most `max_bytes` without splitting a multi-byte character.
pub(crate) fn truncate_at_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Build a plain fragment + byte highlight ranges from a tantivy Snippet.
/// Uses `fragment()` + `highlighted()` ranges only — no HTML round-trip.
/// Locate `raw_fragment` in `content` **before** trim (0298 line-number / next-char).
fn build_snippet(snippet: &tantivy::snippet::Snippet, content: &str) -> Option<BuiltSnippet> {
    let raw_fragment = snippet.fragment();
    if raw_fragment.is_empty() {
        return None;
    }

    let idx = content.find(raw_fragment);
    let line_number = if let Some(idx) = idx {
        if content.is_char_boundary(idx) {
            let lines_before = content[..idx].chars().filter(|&c| c == '\n').count();
            Some(lines_before + 1)
        } else {
            Some(1)
        }
    } else {
        Some(1)
    };

    let truncated = truncate_at_char_boundary(raw_fragment, SNIPPET_MAX_BYTES);
    let fragment = if let Some(idx) = idx {
        trim_mid_identifier(truncated, content, idx)
    } else {
        truncated.to_string()
    };
    let frag_len = fragment.len();

    let mut ranges: Vec<(usize, usize)> = snippet
        .highlighted()
        .iter()
        .filter_map(|r| {
            let start = r.start;
            let end = r.end;
            if start > end || end > frag_len {
                return None;
            }
            if !fragment.is_char_boundary(start) || !fragment.is_char_boundary(end) {
                return None;
            }
            Some((start, end))
        })
        .collect();
    ranges.sort_by_key(|(s, e)| (*s, *e));

    Some(BuiltSnippet {
        fragment,
        ranges,
        line_number,
    })
}

pub struct TantivySearchEngine {
    index: Index,
    reader: IndexReader,
    schema: Schema,
}

/// One scored path from [`TantivySearchEngine::search_trigrams_page`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrigramPageHit {
    pub path: String,
    pub score: f32,
}

/// Count-backed page of content-trigram AND hits.
#[derive(Debug, Clone, PartialEq)]
pub struct TrigramPage {
    pub hits: Vec<TrigramPageHit>,
    pub total_matching: usize,
    pub document_count: usize,
}

/// The index directory: on Windows, `MmapDirectory` wrapped so a commit's atomic
/// `meta.json` replace retries transient access-denied / sharing failures (0626).
fn default_directory(path: &Path) -> Result<Box<dyn tantivy::directory::Directory>> {
    let mmap = tantivy::directory::MmapDirectory::open(path).into_diagnostic()?;
    #[cfg(windows)]
    let directory: Box<dyn tantivy::directory::Directory> = Box::new(
        crate::search::retrying_directory::RetryingDirectory::new(mmap),
    );
    #[cfg(not(windows))]
    let directory: Box<dyn tantivy::directory::Directory> = Box::new(mmap);
    Ok(directory)
}

type DirectoryFactory<'a> = &'a dyn Fn(&Path) -> Result<Box<dyn tantivy::directory::Directory>>;

impl TantivySearchEngine {
    /// Open for reading. The reader follows new commits by itself
    /// (`OnCommitWithDelay`, which starts a `meta.json` watcher thread).
    pub fn open_or_create(path: &Path) -> Result<Self> {
        Self::open_with(path, ReloadPolicy::OnCommitWithDelay, &default_directory)
    }

    /// Open for a process that commits to this index, or that holds an engine
    /// while another engine in the same process commits. The reader is `Manual`:
    /// no `meta.json` watcher thread holds the file open while a commit replaces
    /// it (on Windows that open handle failed the replace with os error 5), and
    /// the caller refreshes with [`Self::reload_reader`] after a commit (0626).
    pub fn open_or_create_for_write(path: &Path) -> Result<Self> {
        Self::open_with(path, ReloadPolicy::Manual, &default_directory)
    }

    /// Test seam: a write-path engine whose directory reports each commit retry
    /// to `hook` instead of sleeping.
    #[cfg(all(test, windows))]
    pub(crate) fn open_for_write_with_retry_hook(
        path: &Path,
        hook: crate::search::retrying_directory::RetryHook,
    ) -> Result<Self> {
        let factory = move |path: &Path| -> Result<Box<dyn tantivy::directory::Directory>> {
            let mmap = tantivy::directory::MmapDirectory::open(path).into_diagnostic()?;
            Ok(Box::new(
                crate::search::retrying_directory::RetryingDirectory::with_hook(mmap, hook.clone()),
            ))
        };
        Self::open_with(path, ReloadPolicy::Manual, &factory)
    }

    fn open_with(
        path: &Path,
        reload: ReloadPolicy,
        directory: DirectoryFactory<'_>,
    ) -> Result<Self> {
        let mut schema_builder = Schema::builder();
        schema_builder.add_text_field("path", TEXT | STORED);
        schema_builder.add_u64_field("line_count", STORED);
        schema_builder.add_text_field("language", TEXT | STORED);

        schema_builder.add_text_field(
            "trigrams",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("code_trigram")
                    .set_index_option(IndexRecordOption::Basic),
            ),
        );

        schema_builder.add_text_field(
            "content",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("code")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ) | STORED,
        );

        let schema = schema_builder.build();

        if !path.exists() {
            std::fs::create_dir_all(path).into_diagnostic()?;
        }

        let index = match Index::open_or_create(directory(path)?, schema.clone()) {
            Ok(idx) => idx,
            Err(tantivy::TantivyError::SchemaError(e)) => {
                tracing::warn!(
                    "Tantivy schema mismatch detected: {}. Re-initializing search index...",
                    e
                );
                // Clear index directory
                let _ = std::fs::remove_dir_all(path);
                let _ = std::fs::create_dir_all(path);
                Index::open_or_create(directory(path)?, schema.clone()).into_diagnostic()?
            }
            Err(e) => return Err(e).into_diagnostic(),
        };

        index.tokenizers().register(
            "code_trigram",
            TextAnalyzer::builder(WhitespaceTokenizer::default())
                .filter(LowerCaser)
                .build(),
        );

        index.tokenizers().register(
            "code",
            TextAnalyzer::builder(CodeIdentifierTokenizer)
                .filter(LowerCaser)
                .build(),
        );

        let reader = index
            .reader_builder()
            .reload_policy(reload)
            .try_into()
            .into_diagnostic()?;

        Ok(Self {
            index,
            reader,
            schema,
        })
    }

    pub fn get_writer(&self, memory_budget_bytes: usize) -> Result<IndexWriter> {
        self.index.writer(memory_budget_bytes).into_diagnostic()
    }

    pub fn reload_reader(&self) -> Result<()> {
        self.reader.reload().into_diagnostic()
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn document_count(&self) -> usize {
        self.reader.searcher().num_docs() as usize
    }

    pub fn search(&self, query_str: &str, limit: usize) -> Result<Vec<SearchResult>> {
        let searcher = self.reader.searcher();
        let content_field = self.schema.get_field("content").into_diagnostic()?;
        let path_field = self.schema.get_field("path").into_diagnostic()?;
        let trigrams_field = self.schema.get_field("trigrams").into_diagnostic()?;
        let line_count_field = self.schema.get_field("line_count").into_diagnostic()?;

        // 1. Trigram Pre-filtering
        // If the query is alphanumeric (likely a symbol or keyword), use trigrams to prune noisy matches.
        let mut pre_filter_query: Option<Box<dyn tantivy::query::Query>> = None;
        if query_str.len() >= 3 && query_str.chars().all(|c| c.is_alphanumeric() || c == '_') {
            let tgrams = crate::search::trigram::extract_trigrams(query_str);
            if !tgrams.is_empty() {
                let mut subqueries: Vec<(tantivy::query::Occur, Box<dyn tantivy::query::Query>)> =
                    Vec::new();
                for t in tgrams {
                    let term = Term::from_field_text(trigrams_field, &t.to_lowercase());
                    subqueries.push((
                        tantivy::query::Occur::Must,
                        Box::new(tantivy::query::TermQuery::new(
                            term,
                            IndexRecordOption::Basic,
                        )),
                    ));
                }
                pre_filter_query = Some(Box::new(tantivy::query::BooleanQuery::new(subqueries)));
            }
        }

        // 2. Standard BM25 Ranking
        let query_parser = QueryParser::for_index(&self.index, vec![content_field, path_field]);
        // `(` or `*` alone would be read as "everything".
        if !query_str.trim().is_empty() && !query_str.chars().any(char::is_alphanumeric) {
            return Err(miette::miette!(
                "The query has no word to search for: {query_str}"
            ));
        }
        let query_text = without_apostrophes(query_str);
        let bm25_query = match query_parser.parse_query(&query_text) {
            Ok(query) => query,
            Err(e) => {
                tracing::debug!("Query is not valid query syntax, reading it tolerantly: {e}");
                self.parse_tolerantly(&query_parser, &query_text, e)?
            }
        };

        // Combined query: (Trigrams MUST match) AND (BM25 ranking)
        let final_query: Box<dyn tantivy::query::Query> = if let Some(trigram_q) = pre_filter_query
        {
            Box::new(tantivy::query::BooleanQuery::new(vec![
                (tantivy::query::Occur::Must, trigram_q),
                (tantivy::query::Occur::Must, bm25_query),
            ]))
        } else {
            bm25_query
        };

        let snippet_generator =
            SnippetGenerator::create(&searcher, &*final_query, content_field).into_diagnostic()?;

        let top_docs = searcher
            .search(&final_query, &TopDocs::with_limit(limit).order_by_score())
            .into_diagnostic()?;

        let mut results = Vec::new();
        for (score, doc_address) in top_docs {
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address).into_diagnostic()?;

            let path = retrieved_doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();

            let line_count = retrieved_doc
                .get_first(line_count_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;

            let mut snippet_opt = None;
            let mut ranges_opt = None;
            let mut line_number_opt = None;

            if let Some(content_val) = retrieved_doc
                .get_first(content_field)
                .and_then(|v| v.as_str())
            {
                let snippet = snippet_generator.snippet_from_doc(&retrieved_doc);
                if let Some(built) = build_snippet(&snippet, content_val) {
                    snippet_opt = Some(built.fragment);
                    ranges_opt = Some(built.ranges);
                    line_number_opt = built.line_number;
                }
            }

            results.push(SearchResult {
                path,
                line_count,
                score,
                snippet: snippet_opt,
                highlight_ranges: ranges_opt,
                line_number: line_number_opt,
            });
        }

        Ok(results)
    }

    /// Best-effort reading of text that is not valid query syntax. A query of
    /// exclusions only stays an error: it must not find what it excludes, nor
    /// everything else.
    fn parse_tolerantly(
        &self,
        parser: &QueryParser,
        query_str: &str,
        strict_error: QueryParserError,
    ) -> Result<Box<dyn Query>> {
        if matches!(strict_error, QueryParserError::AllButQueryForbidden) {
            return Err(strict_error).into_diagnostic();
        }
        let text = tolerant_query_text(query_str, |name| self.schema.get_field(name).is_ok());
        let (query, errors) = parser.parse_query_lenient(&text);
        match errors
            .into_iter()
            .find(|e| matches!(e, QueryParserError::AllButQueryForbidden))
        {
            Some(e) => Err(e).into_diagnostic(),
            None => Ok(query),
        }
    }

    /// Exact full-identifier term match on the content field (lowercased).
    ///
    /// Prefers precision over QueryParser OR-disjunction for multi-part snake_case
    /// ids: post-0141 dual-emit indexes the full id as a single token, so a
    /// TermQuery on the lowercased full identifier is the right locate primitive
    /// for ask local grounding (0142).
    pub fn search_term_exact(&self, term: &str, limit: usize) -> Result<Vec<SearchResult>> {
        use tantivy::query::TermQuery;

        let searcher = self.reader.searcher();
        let content_field = self.schema.get_field("content").into_diagnostic()?;
        let path_field = self.schema.get_field("path").into_diagnostic()?;
        let line_count_field = self.schema.get_field("line_count").into_diagnostic()?;

        let term = Term::from_field_text(content_field, &term.to_lowercase());
        let term_query = TermQuery::new(term, IndexRecordOption::WithFreqsAndPositions);

        let snippet_generator =
            SnippetGenerator::create(&searcher, &term_query, content_field).into_diagnostic()?;

        let top_docs = searcher
            .search(&term_query, &TopDocs::with_limit(limit).order_by_score())
            .into_diagnostic()?;

        let mut results = Vec::new();
        for (score, doc_address) in top_docs {
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address).into_diagnostic()?;

            let path = retrieved_doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();

            let line_count = retrieved_doc
                .get_first(line_count_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;

            let mut snippet_opt = None;
            let mut ranges_opt = None;
            let mut line_number_opt = None;

            if let Some(content_val) = retrieved_doc
                .get_first(content_field)
                .and_then(|v| v.as_str())
            {
                let snippet = snippet_generator.snippet_from_doc(&retrieved_doc);
                if let Some(built) = build_snippet(&snippet, content_val) {
                    snippet_opt = Some(built.fragment);
                    ranges_opt = Some(built.ranges);
                    line_number_opt = built.line_number;
                }
            }

            results.push(SearchResult {
                path,
                line_count,
                score,
                snippet: snippet_opt,
                highlight_ranges: ranges_opt,
                line_number: line_number_opt,
            });
        }

        Ok(results)
    }

    pub fn search_fuzzy(&self, query_str: &str, limit: usize) -> Result<Vec<SearchResult>> {
        use tantivy::query::FuzzyTermQuery;

        let searcher = self.reader.searcher();
        let content_field = self.schema.get_field("content").into_diagnostic()?;
        let path_field = self.schema.get_field("path").into_diagnostic()?;
        let line_count_field = self.schema.get_field("line_count").into_diagnostic()?;

        let term = Term::from_field_text(content_field, &query_str.to_lowercase());
        let fuzzy_query = Box::new(FuzzyTermQuery::new(term, 2, true));

        let snippet_generator =
            SnippetGenerator::create(&searcher, &*fuzzy_query, content_field).into_diagnostic()?;

        let top_docs = searcher
            .search(&*fuzzy_query, &TopDocs::with_limit(limit).order_by_score())
            .into_diagnostic()?;

        let mut results = Vec::new();
        for (score, doc_address) in top_docs {
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address).into_diagnostic()?;

            let path = retrieved_doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();

            let line_count = retrieved_doc
                .get_first(line_count_field)
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;

            let mut snippet_opt = None;
            let mut ranges_opt = None;
            let mut line_number_opt = None;

            if let Some(content_val) = retrieved_doc
                .get_first(content_field)
                .and_then(|v| v.as_str())
            {
                let snippet = snippet_generator.snippet_from_doc(&retrieved_doc);
                if let Some(built) = build_snippet(&snippet, content_val) {
                    snippet_opt = Some(built.fragment);
                    ranges_opt = Some(built.ranges);
                    line_number_opt = built.line_number;
                }
            }

            results.push(SearchResult {
                path,
                line_count,
                score,
                snippet: snippet_opt,
                highlight_ranges: ranges_opt,
                line_number: line_number_opt,
            });
        }

        Ok(results)
    }

    /// Path-only wrapper for [`RegexFilter`] (`REGEX_CANDIDATE_CAP`).
    pub fn search_trigrams(&self, trigrams: &[String], limit: usize) -> Result<Vec<String>> {
        Ok(self
            .search_trigrams_page(trigrams, limit)?
            .hits
            .into_iter()
            .map(|hit| hit.path)
            .collect())
    }

    /// AND of lowercase content-trigram terms; Count + TopDocs page.
    ///
    /// Does not call `TopDocs::with_limit(0)` (tantivy 0.26 panics).
    pub fn search_trigrams_page(&self, trigrams: &[String], limit: usize) -> Result<TrigramPage> {
        use tantivy::query::BooleanQuery;
        use tantivy::query::TermQuery;

        let searcher = self.reader.searcher();
        let document_count = searcher.num_docs() as usize;
        if limit == 0 || trigrams.is_empty() {
            return Ok(TrigramPage {
                hits: Vec::new(),
                total_matching: 0,
                document_count,
            });
        }

        let trigrams_field = self.schema.get_field("trigrams").into_diagnostic()?;
        let path_field = self.schema.get_field("path").into_diagnostic()?;

        let mut subqueries: Vec<(tantivy::query::Occur, Box<dyn tantivy::query::Query>)> =
            Vec::new();
        for trigram in trigrams {
            let lower = trigram.to_lowercase();
            let term = Term::from_field_text(trigrams_field, &lower);
            let query = TermQuery::new(term, IndexRecordOption::Basic);
            subqueries.push((tantivy::query::Occur::Must, Box::new(query)));
        }

        let query = BooleanQuery::new(subqueries);
        let (total_matching, top_docs) = searcher
            .search(
                &query,
                &(Count, TopDocs::with_limit(limit).order_by_score()),
            )
            .into_diagnostic()?;

        let mut hits = Vec::new();
        for (score, doc_address) in top_docs {
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address).into_diagnostic()?;
            let path = retrieved_doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            hits.push(TrigramPageHit { path, score });
        }

        Ok(TrigramPage {
            hits,
            total_matching,
            document_count,
        })
    }

    pub fn all_paths(&self, limit: usize) -> Result<Vec<String>> {
        use tantivy::query::AllQuery;

        let searcher = self.reader.searcher();
        let path_field = self.schema.get_field("path").into_diagnostic()?;

        let top_docs = searcher
            .search(&AllQuery, &TopDocs::with_limit(limit).order_by_score())
            .into_diagnostic()?;

        let mut results = Vec::new();
        for (_score, doc_address) in top_docs {
            let retrieved_doc: TantivyDocument = searcher.doc(doc_address).into_diagnostic()?;
            let path = retrieved_doc
                .get_first(path_field)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            results.push(path);
        }

        Ok(results)
    }

    pub fn clear(&self) -> Result<()> {
        let mut writer = self.get_writer(50_000_000)?;
        writer.delete_all_documents().into_diagnostic()?;
        writer.commit().into_diagnostic()?;
        Ok(())
    }

    pub fn segment_count(&self) -> Result<usize> {
        let searcher = self.reader.searcher();
        Ok(searcher.segment_readers().len())
    }

    pub fn verify_index_integrity(&self, index_path: &Path) -> Result<()> {
        let meta_path = index_path.join("meta.json");
        if !meta_path.exists() {
            return Err(miette::miette!(
                "Index meta.json missing at {:?}",
                meta_path
            ));
        }

        let meta_content = std::fs::read_to_string(&meta_path).into_diagnostic()?;
        let meta: serde_json::Value = serde_json::from_str(&meta_content).into_diagnostic()?;

        let segments = meta
            .get("segments")
            .and_then(|v| v.as_array())
            .ok_or_else(|| miette::miette!("Malformed meta.json: 'segments' field missing"))?;

        for segment in segments {
            let id = segment
                .get("segment_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| miette::miette!("Malformed meta.json: 'segment_id' missing"))?;

            let clean_id = id.replace("-", "");
            let store_file = index_path.join(format!("{}.store", clean_id));

            if !store_file.exists() {
                let mut files = Vec::new();
                if let Ok(entries) = std::fs::read_dir(index_path) {
                    for entry in entries.flatten() {
                        files.push(entry.file_name().to_string_lossy().to_string());
                    }
                }
                return Err(miette::miette!(
                    "Tantivy segment file missing: {:?}. The index is corrupt or incomplete. Files in directory: {:?}",
                    store_file,
                    files
                ));
            }
        }

        Ok(())
    }
}

#[derive(Clone)]
pub struct CodeIdentifierTokenizer;

impl Tokenizer for CodeIdentifierTokenizer {
    type TokenStream<'a> = CodeIdentifierTokenStream<'a>;
    fn token_stream<'a>(&mut self, text: &'a str) -> Self::TokenStream<'a> {
        CodeIdentifierTokenStream {
            text,
            chars: text.char_indices().collect(),
            index: 0,
            token: Token::default(),
            pending: std::collections::VecDeque::new(),
            next_position: 0,
        }
    }
}

/// Pending dual-emit / multi-piece token ready to surface from [`advance`].
struct PendingToken {
    text: String,
    offset_from: usize,
    offset_to: usize,
    position: usize,
    position_length: usize,
}

pub struct CodeIdentifierTokenStream<'a> {
    text: &'a str,
    chars: Vec<(usize, char)>,
    index: usize,
    token: Token,
    pending: std::collections::VecDeque<PendingToken>,
    next_position: usize,
}

impl CodeIdentifierTokenStream<'_> {
    fn emit_pending(&mut self, pending: PendingToken) {
        self.token.offset_from = pending.offset_from;
        self.token.offset_to = pending.offset_to;
        self.token.text = pending.text;
        self.token.position = pending.position;
        self.token.position_length = pending.position_length;
    }

    fn take_next_position(&mut self) -> usize {
        let pos = self.next_position;
        self.next_position = self.next_position.wrapping_add(1);
        pos
    }

    /// True if `c` may start or continue a code identifier (alnum or `_` glue).
    fn is_ident_char(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    /// Split pure-alnum span with existing camelCase / PascalCase rules.
    /// Two or more pieces also dual-emit the full identifier first (0141 analog).
    fn enqueue_camel_case_pieces(&mut self, start_char: usize, end_char: usize) {
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut i = start_char;
        while i < end_char {
            let piece_start_char = i;
            let first_char = self.chars[i].1;
            i += 1;
            let mut prev_char = first_char;
            while i < end_char {
                let curr_char = self.chars[i].1;

                if prev_char.is_lowercase() && curr_char.is_uppercase() {
                    break;
                }

                if prev_char.is_uppercase() && curr_char.is_uppercase() && i + 1 < end_char {
                    let next_char = self.chars[i + 1].1;
                    if next_char.is_lowercase() {
                        break;
                    }
                }

                prev_char = curr_char;
                i += 1;
            }
            pieces.push((piece_start_char, i));
        }

        if pieces.len() >= 2 {
            let offset_from = self.chars[start_char].0;
            let offset_to = if end_char < self.chars.len() {
                self.chars[end_char].0
            } else {
                self.text.len()
            };
            let position = self.take_next_position();
            self.pending.push_back(PendingToken {
                text: self.text[offset_from..offset_to].to_string(),
                offset_from,
                offset_to,
                position,
                position_length: pieces.len(),
            });
        }

        for (piece_start_char, piece_end_char) in pieces {
            let offset_from = self.chars[piece_start_char].0;
            let offset_to = if piece_end_char < self.chars.len() {
                self.chars[piece_end_char].0
            } else {
                self.text.len()
            };
            let position = self.take_next_position();
            self.pending.push_back(PendingToken {
                text: self.text[offset_from..offset_to].to_string(),
                offset_from,
                offset_to,
                position,
                position_length: 1,
            });
        }
    }

    /// Dual-emit full underscore identifier + non-empty `_`-parts.
    fn enqueue_underscore_dual(&mut self, offset_from: usize, offset_to: usize) {
        let full = &self.text[offset_from..offset_to];
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut part_start = offset_from;
        for (rel, ch) in full.char_indices() {
            if ch == '_' {
                let part_end = offset_from + rel;
                if part_end > part_start {
                    parts.push((part_start, part_end));
                }
                part_start = part_end + ch.len_utf8();
            }
        }
        if offset_to > part_start {
            parts.push((part_start, offset_to));
        }

        let num_parts = parts.len();
        let full_position_length = if num_parts == 0 { 1 } else { num_parts };

        let full_pos = self.take_next_position();
        self.pending.push_back(PendingToken {
            text: full.to_string(),
            offset_from,
            offset_to,
            position: full_pos,
            position_length: full_position_length,
        });

        for (p_from, p_to) in parts {
            let position = self.take_next_position();
            self.pending.push_back(PendingToken {
                text: self.text[p_from..p_to].to_string(),
                offset_from: p_from,
                offset_to: p_to,
                position,
                position_length: 1,
            });
        }
    }
}

impl TokenStream for CodeIdentifierTokenStream<'_> {
    fn advance(&mut self) -> bool {
        if let Some(pending) = self.pending.pop_front() {
            self.emit_pending(pending);
            return true;
        }

        // Skip non-identifier characters. `_` is identifier glue (may start ids).
        while self.index < self.chars.len() && !Self::is_ident_char(self.chars[self.index].1) {
            self.index += 1;
        }

        if self.index >= self.chars.len() {
            return false;
        }

        let start_char = self.index;
        let offset_from = self.chars[start_char].0;

        // Collect maximal identifier (alnum + `_`).
        while self.index < self.chars.len() && Self::is_ident_char(self.chars[self.index].1) {
            self.index += 1;
        }

        let end_char = self.index;
        let offset_to = if end_char < self.chars.len() {
            self.chars[end_char].0
        } else {
            self.text.len()
        };

        let ident = &self.text[offset_from..offset_to];
        if ident.contains('_') {
            self.enqueue_underscore_dual(offset_from, offset_to);
        } else {
            // Pure alphanumeric: camelCase / PascalCase; dual-emit full when 2+ pieces.
            self.enqueue_camel_case_pieces(start_char, end_char);
        }

        if let Some(pending) = self.pending.pop_front() {
            self.emit_pending(pending);
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

/// An apostrophe is not a quote: `the file's and the user's` must not become the
/// phrase between the two. The tokenizer splits at `'` as well, so a space finds
/// the same words. Single quotes around a phrase keep their meaning.
fn without_apostrophes(query: &str) -> String {
    let chars: Vec<char> = query.chars().collect();
    let after_word = |i: usize| {
        i > 0
            && chars
                .get(i - 1)
                .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let opens_phrase = chars
        .iter()
        .enumerate()
        .any(|(i, c)| *c == '\'' && !after_word(i));
    chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let inside_word =
                after_word(i) && chars.get(i + 1).is_some_and(|c| c.is_alphanumeric());
            if c == '\'' && (inside_word || !opens_phrase) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Remove what makes the lenient parser drop words a person typed. It stops at
/// an unmatched `)` or `^`, and reads a leading `/`, `[`, `{`, `<` or `>` as
/// the start of a regex, set or range that can swallow the rest of the text.
/// `word:` that names no field would drop the word after it.
fn tolerant_query_text(query: &str, is_field: impl Fn(&str) -> bool) -> String {
    // `-(zebra)` still excludes when its brackets go.
    let blanked = query
        .replace("-(", "-")
        .replace(['(', ')', '[', ']', '{', '}', '^'], " ");
    // `Config::load` alone names one thing: its parts belong together.
    let name = blanked.trim();
    if name.contains("::")
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':'))
    {
        return format!("\"{name}\"");
    }
    let mut words: Vec<String> = Vec::new();
    for word in blanked.split_whitespace() {
        // `--no-verify` is the name of a flag, not an exclusion.
        let word = word.strip_prefix("--").unwrap_or(word);
        match word.split_once(':') {
            Some((name, _)) if !is_field(name.trim_start_matches(['+', '-'])) => {
                // `C:/dev/src/lib.rs`: a full path is not in the index, which
                // holds relative ones, so each part is a word of its own.
                // `src/lib.rs:42` keeps its path together.
                let relative = name.contains(['/', '\\']);
                let splits = |c: char| c == ':' || (!relative && matches!(c, '/' | '\\'));
                for (i, part) in word.split(splits).enumerate() {
                    let part = if i == 0 {
                        part
                    } else {
                        part.trim_start_matches(['+', '-'])
                    };
                    words.push(without_leading_syntax(part).to_string());
                }
            }
            // `path:/src` opens a regex that `path:/src/` closes.
            Some((name, value)) if value.starts_with('/') && !value[1..].ends_with('/') => {
                match value.trim_start_matches('/') {
                    "" => words.push(name.to_string()),
                    value => words.push(format!("{name}:{value}")),
                }
            }
            _ => words.push(without_leading_syntax(word).to_string()),
        }
    }
    // A sign on its own (`the cache - why`) would act on the word after it.
    words.retain(|word| !word.chars().all(|c| matches!(c, '+' | '-' | '*')));
    words.join(" ")
}

/// `/health`, `-/health` and `<T` without the signs that open a regex or range.
fn without_leading_syntax(word: &str) -> &str {
    if word
        .trim_start_matches(['+', '-'])
        .starts_with(['/', '<', '>'])
    {
        word.trim_start_matches(['+', '-', '/', '<', '>'])
    } else {
        word
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::format_stamp::stamp_matches;
    use crate::search::trigram::extract_trigrams;
    use std::collections::BTreeMap;
    use std::path::Path;
    use tempfile::TempDir;

    fn copy_dir(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).expect("create copy dir");
        for entry in std::fs::read_dir(src).expect("read fixture dir") {
            let entry = entry.expect("fixture entry");
            let to = dst.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_dir(&entry.path(), &to);
            } else {
                std::fs::copy(entry.path(), &to).expect("copy fixture file");
            }
        }
    }

    fn payload_bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(dir).expect("read index dir") {
            let entry = entry.expect("index entry");
            let name = entry.file_name().to_string_lossy().to_string();
            if name.contains(".tantivy-") && name.ends_with(".lock") {
                continue;
            }
            if entry.file_type().expect("file type").is_file() {
                out.insert(name, std::fs::read(entry.path()).expect("read payload"));
            }
        }
        out
    }

    #[test]
    #[allow(non_snake_case)] // 026/027 are the crate lines; rustc rejects this identifier as non_snake_case.
    fn tantivy_026_index__opens_on_027__returns_stored_path() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tantivy_026_min");
        let written_by = std::fs::read_to_string(root.join("WRITTEN_BY.txt")).expect("writer note");
        assert_eq!(
            written_by.trim(),
            "tantivy v0.26.2",
            "fixture must be the pre-bump lock, which resolves tantivy v0.26.2"
        );

        let fixture = root.join("index");
        let tmp = TempDir::new().expect("tempdir");
        copy_dir(&fixture, tmp.path());
        let before = payload_bytes(tmp.path());
        assert!(before.contains_key("meta.json"));
        assert!(before.contains_key("ledgerful_search_format"));

        let engine = TantivySearchEngine::open_or_create(tmp.path()).expect("open 0.26 fixture");
        let searcher = engine.reader.searcher();
        let path_field = engine.schema.get_field("path").expect("path field");
        let line_field = engine.schema.get_field("line_count").expect("line_count");
        let top = searcher
            .search(
                &tantivy::query::AllQuery,
                &TopDocs::with_limit(5).order_by_score(),
            )
            .expect("search");
        assert_eq!(top.len(), 1, "the fixture has one document");
        let doc: TantivyDocument = searcher.doc(top[0].1).expect("doc");
        assert_eq!(
            doc.get_first(path_field).and_then(|v| v.as_str()),
            Some("src/alpha.rs")
        );
        assert_eq!(doc.get_first(line_field).and_then(|v| v.as_u64()), Some(1));
        assert!(stamp_matches(tmp.path()));
        assert!(!crate::search::format_stamp::needs_format_rebuild(
            tmp.path()
        ));
        assert_eq!(before, payload_bytes(tmp.path()));
    }

    #[test]
    fn truncate_at_char_boundary_ascii() {
        assert_eq!(truncate_at_char_boundary("hello world", 5), "hello");
        assert_eq!(truncate_at_char_boundary("short", 100), "short");
    }

    #[test]
    fn normalize_search_path_backslash_to_slash() {
        assert_eq!(
            normalize_search_path("src\\commands\\foo.rs"),
            "src/commands/foo.rs"
        );
        assert_eq!(
            normalize_search_path("src/commands/foo.rs"),
            "src/commands/foo.rs"
        );
        assert_eq!(normalize_search_path("src\\foo/bar.rs"), "src/foo/bar.rs");
    }

    #[test]
    fn trim_mid_identifier_packet_opts_walks_back() {
        let full = "fn emit_packet(packet_opts: &Pkt)";
        let fragment = "emit_packet(packet";
        let idx = full.find(fragment).expect("fragment in full");
        assert_eq!(trim_mid_identifier(fragment, full, idx), "emit_packet(");
    }

    #[test]
    fn trim_mid_identifier_packet_colon_preserves() {
        let full = "fn emit_packet(packet: &Pkt)";
        let fragment = "emit_packet(packet";
        let idx = full.find(fragment).expect("fragment in full");
        assert_eq!(
            trim_mid_identifier(fragment, full, idx),
            "emit_packet(packet"
        );
    }

    #[test]
    fn trim_mid_identifier_eof_complete_ident_stays() {
        let full = "hello ChangedClass";
        assert_eq!(trim_mid_identifier(full, full, 0), full);
    }

    #[test]
    fn trim_mid_identifier_json_flag_stays() {
        let full = "agents use --json for envelopes";
        let fragment = "agents use --json";
        let idx = full.find(fragment).expect("in full");
        assert_eq!(trim_mid_identifier(fragment, full, idx), fragment);
    }

    #[test]
    fn trim_mid_identifier_empty_walk_back_keeps_slice() {
        let full = "ChangedClassCounts";
        let fragment = "ChangedClass";
        assert_eq!(trim_mid_identifier(fragment, full, 0), fragment);
    }

    #[test]
    fn truncate_at_char_boundary_cjk_and_emoji() {
        // "中" is 3 bytes; max_bytes=4 would land mid-"文" if sliced blind.
        let s = "中文emoji😀boundary";
        let t = truncate_at_char_boundary(s, 4);
        assert!(t.is_char_boundary(t.len()));
        assert!(!t.contains('\u{FFFD}'));
        // 4 bytes → only first CJK char (3 bytes), not mid-second-char.
        assert_eq!(t, "中");

        // 4-byte emoji: landing max_bytes inside the emoji must not split it.
        let with_emoji = "ab😀cd";
        // 'a','b' = 2 bytes, emoji = 4 bytes → at max 3 we keep "ab"
        let t2 = truncate_at_char_boundary(with_emoji, 3);
        assert_eq!(t2, "ab");
        assert!(t2.is_char_boundary(t2.len()));
    }

    fn make_engine(dir: &TempDir) -> TantivySearchEngine {
        TantivySearchEngine::open_or_create_for_write(dir.path()).expect("open_or_create")
    }

    /// Stage one document on a new writer without committing it.
    fn stage_doc(engine: &TantivySearchEngine, path: &str) -> IndexWriter {
        let path_field = engine.schema().get_field("path").expect("path field");
        let writer = engine.get_writer(15_000_000).expect("writer");
        let mut doc = TantivyDocument::default();
        doc.add_text(path_field, path);
        writer.add_document(doc).expect("add_document");
        writer
    }

    /// 0626 T-1a, characterization: on Windows a plain `MmapDirectory` commit
    /// fails while another handle is open on `meta.json`. This is the mechanism
    /// the retry exists for; if it ever stops failing here, the retry test below
    /// no longer proves anything and this test says so.
    #[cfg(windows)]
    #[test]
    fn held_meta_json_handle_fails_a_plain_commit() {
        let dir = TempDir::new().expect("tempdir");
        let mut builder = Schema::builder();
        let body = builder.add_text_field("body", TEXT | STORED);
        let index = Index::create_in_dir(dir.path(), builder.build()).expect("create index");
        let commit_one = |text: &str| {
            let mut writer: IndexWriter = index
                .writer_with_num_threads(1, 15_000_000)
                .expect("writer");
            let mut doc = TantivyDocument::default();
            doc.add_text(body, text);
            writer.add_document(doc).expect("add_document");
            writer.commit()
        };
        commit_one("first").expect("initial commit");
        let held = std::fs::File::open(dir.path().join("meta.json")).expect("hold meta.json");
        let held_result = commit_one("second");
        let code = match &held_result {
            Err(tantivy::TantivyError::IoError(error)) => error.raw_os_error(),
            other => panic!(
                "precondition: a commit with meta.json held open must fail with an OS error on \
                 Windows, got {other:?}"
            ),
        };
        eprintln!("T-1a plain commit with meta.json held: os error {code:?}");
        assert!(
            matches!(code, Some(5 | 32)),
            "expected access denied (5) or sharing violation (32), got {held_result:?}"
        );
        drop(held);
        // A fresh writer: the failed one is dropped by the closure.
        commit_one("third").expect("commit after the handle is released");
    }

    /// 0626 T-1d: the engine's Windows directory retries the `meta.json` replace.
    /// The test holds `meta.json` open; the retry hook releases it on the first
    /// retry, so attempt one must fail with 5/32 and attempt two must succeed.
    /// Deterministic: the write-path engine has no watcher, so the test's handle
    /// is the only holder.
    #[cfg(windows)]
    #[test]
    fn commit_retries_through_the_injected_sleep_hook() {
        use crate::search::retrying_directory::{RETRY_BACKOFF_MS, RetryHook};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        type Seen = Vec<(usize, Option<i32>, Duration)>;
        let dir = TempDir::new().expect("tempdir");
        let held: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
        let seen: Arc<Mutex<Seen>> = Arc::new(Mutex::new(Vec::new()));
        let hook: RetryHook = {
            let held = Arc::clone(&held);
            let seen = Arc::clone(&seen);
            Arc::new(move |attempt, error, delay| {
                seen.lock()
                    .unwrap()
                    .push((attempt, error.raw_os_error(), delay));
                held.lock().unwrap().take();
            })
        };
        let engine =
            TantivySearchEngine::open_for_write_with_retry_hook(dir.path(), hook).expect("open");
        index_doc(&engine, "src/first.rs", "fn first() {}");
        seen.lock().unwrap().clear();

        let mut writer = stage_doc(&engine, "src/second.rs");
        *held.lock().unwrap() =
            Some(std::fs::File::open(dir.path().join("meta.json")).expect("hold meta.json"));
        let result = writer.commit();
        let seen = seen.lock().unwrap().clone();
        eprintln!(
            "T-1d commit {:?}; retries (attempt, os code, delay) {seen:?}",
            result.as_ref().map(|_| ())
        );
        assert!(
            result.is_ok(),
            "commit with meta.json held until the first retry: {result:?}; retries {seen:?}"
        );
        assert!(
            !seen.is_empty(),
            "attempt one must fail while the handle is held (else this test is vacuous)"
        );
        assert!(
            seen.iter().all(|(_, code, _)| matches!(code, Some(5 | 32))),
            "only access denied / sharing violation are retried: {seen:?}"
        );
        assert_eq!(
            (seen[0].0, seen[0].2),
            (1, Duration::from_millis(RETRY_BACKOFF_MS[0])),
            "the first retry follows attempt 1 after the first backoff"
        );
        assert!(held.lock().unwrap().is_none(), "hook released the handle");
        engine.reload_reader().expect("reload");
        assert_eq!(
            engine.document_count(),
            2,
            "the retried commit's data is present"
        );
    }

    /// 0626 T-1e: the write-path engine's reader never reloads by itself (no
    /// watcher), and sees a commit only after `reload_reader()`.
    #[test]
    fn write_constructor_reader_stays_put_until_reload() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/first.rs", "fn first() {}");
        assert_eq!(engine.document_count(), 1);
        let mut writer = stage_doc(&engine, "src/second.rs");
        writer.commit().expect("commit");
        // Twice tantivy's 500 ms meta-file poll.
        std::thread::sleep(std::time::Duration::from_millis(1000));
        assert_eq!(
            engine.document_count(),
            1,
            "a manual reader must not pick up a commit on its own"
        );
        engine.reload_reader().expect("reload");
        assert_eq!(engine.document_count(), 2);
    }

    fn index_doc(engine: &TantivySearchEngine, path: &str, content: &str) {
        let schema = engine.schema();
        let path_field = schema.get_field("path").expect("path field");
        let content_field = schema.get_field("content").expect("content field");
        let line_count_field = schema.get_field("line_count").expect("line_count field");
        let trigrams_field = schema.get_field("trigrams").expect("trigrams field");

        let tgrams_str = extract_trigrams(content)
            .into_iter()
            .collect::<Vec<_>>()
            .join(" ");

        let mut writer = engine.get_writer(15_000_000).expect("writer");
        let mut doc = TantivyDocument::default();
        doc.add_text(path_field, path);
        doc.add_text(content_field, content);
        doc.add_u64(line_count_field, 1);
        doc.add_text(trigrams_field, &tgrams_str);
        writer.add_document(doc).expect("add_document");
        writer.commit().expect("commit");
        engine.reload_reader().expect("reload_reader");
    }

    #[test]
    fn trigram_search_finds_underscore_identifier() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(
            &engine,
            "src/search/regex_filter.rs",
            "fn execute_scan() {}",
        );
        let tgrams: Vec<String> = extract_trigrams("execute_scan").into_iter().collect();
        let results = engine
            .search_trigrams(&tgrams, 10)
            .expect("search_trigrams");
        assert!(!results.is_empty());
    }

    #[test]
    fn trigram_search_finds_storage_cozo() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/state/cozo.rs", "struct storage_cozo {}");
        let tgrams: Vec<String> = extract_trigrams("storage_cozo").into_iter().collect();
        let results = engine
            .search_trigrams(&tgrams, 10)
            .expect("search_trigrams");
        assert!(!results.is_empty());
    }

    #[test]
    fn trigram_search_finds_non_underscore_pattern() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/main.rs", "struct MainRunner {}");
        let tgrams: Vec<String> = extract_trigrams("MainRunner").into_iter().collect();
        let results = engine
            .search_trigrams(&tgrams, 10)
            .expect("search_trigrams");
        assert!(!results.is_empty());
    }

    #[test]
    fn search_trigrams_page_counts_and_truncates() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/ledger.rs", "fn ledger_commit() {}");
        index_doc(
            &engine,
            "tests/fixtures/checksum.sha256",
            "ledger checksum body",
        );
        let page = engine
            .search_trigrams_page(&["led".into(), "ger".into()], 1)
            .expect("search_trigrams_page");
        assert_eq!(page.hits.len(), 1);
        assert!(
            page.total_matching >= 2,
            "total_matching={}",
            page.total_matching
        );
        assert!(page.hits.len() < page.total_matching);
        assert!(page.hits[0].score > 0.0 && page.hits[0].score.is_finite());
        let paths: Vec<String> = page.hits.iter().map(|h| h.path.clone()).collect();
        let wrapped = engine
            .search_trigrams(&["led".into(), "ger".into()], 1)
            .expect("wrapper");
        assert_eq!(wrapped, paths);
    }

    #[test]
    fn search_trigrams_wrapper_still_returns_paths() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/ledger.rs", "fn ledger_commit() {}");
        let wrapped = engine
            .search_trigrams(&["led".into(), "ger".into()], 10)
            .expect("wrapper");
        let page = engine
            .search_trigrams_page(&["led".into(), "ger".into()], 10)
            .expect("page");
        let page_paths: Vec<String> = page.hits.iter().map(|h| h.path.clone()).collect();
        assert_eq!(wrapped, page_paths);
        assert!(wrapped.iter().any(|p| p == "src/ledger.rs"));
    }

    #[test]
    fn search_trigrams_page_limit_zero_skips_topdocs() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/ledger.rs", "fn ledger_commit() {}");
        let page = engine
            .search_trigrams_page(&["led".into()], 0)
            .expect("limit 0");
        assert!(page.hits.is_empty());
        assert_eq!(page.total_matching, 0);
        assert_eq!(page.document_count, 1);
    }

    fn collect_tokens(text: &str) -> Vec<Token> {
        let mut tokenizer = CodeIdentifierTokenizer;
        let mut stream = tokenizer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().clone());
        }
        out
    }

    #[test]
    fn code_identifier_dual_emit_snake_case() {
        let tokens = collect_tokens("verify_step_key");
        let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert!(
            texts.contains(&"verify_step_key"),
            "expected full token, got {texts:?}"
        );
        assert!(texts.contains(&"verify"), "expected part verify: {texts:?}");
        assert!(texts.contains(&"step"), "expected part step: {texts:?}");
        assert!(texts.contains(&"key"), "expected part key: {texts:?}");

        let full = tokens
            .iter()
            .find(|t| t.text == "verify_step_key")
            .expect("full");
        assert_eq!(full.position_length, 3);
        assert_eq!(full.offset_from, 0);
        assert_eq!(full.offset_to, "verify_step_key".len());

        let parts: Vec<&Token> = tokens
            .iter()
            .filter(|t| matches!(t.text.as_str(), "verify" | "step" | "key"))
            .collect();
        assert_eq!(parts.len(), 3);
        for p in &parts {
            assert_eq!(p.position_length, 1);
            assert_eq!(&text_slice(p), p.text.as_str());
        }

        // Sequential positions per emitted token.
        let mut positions: Vec<usize> = tokens.iter().map(|t| t.position).collect();
        positions.sort();
        assert_eq!(positions, (0..tokens.len()).collect::<Vec<_>>());
        // Full first, then parts in order.
        assert_eq!(tokens[0].text, "verify_step_key");
        assert_eq!(tokens[0].position, 0);
        assert_eq!(tokens[1].text, "verify");
        assert_eq!(tokens[1].position, 1);
        assert_eq!(tokens[2].text, "step");
        assert_eq!(tokens[2].position, 2);
        assert_eq!(tokens[3].text, "key");
        assert_eq!(tokens[3].position, 3);
    }

    fn text_slice(t: &Token) -> String {
        // Offsets validated against the source used in dual-emit test.
        "verify_step_key"[t.offset_from..t.offset_to].to_string()
    }

    #[test]
    fn code_identifier_camel_case_preserved() {
        let tokens = collect_tokens("MainRunner");
        let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, vec!["MainRunner", "Main", "Runner"]);
        assert_eq!(tokens[0].position_length, 2);
        assert_eq!(tokens[1].position_length, 1);
        assert_eq!(tokens[2].position_length, 1);
        assert_eq!(tokens[0].position, 0);
        assert_eq!(tokens[1].position, 1);
        assert_eq!(tokens[2].position, 2);
    }

    #[test]
    fn code_identifier_dual_emit_pascal_case() {
        let tokens = collect_tokens("ProvenanceAction");
        let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert!(
            texts.contains(&"ProvenanceAction"),
            "expected full token, got {texts:?}"
        );
        assert!(
            texts.contains(&"Provenance"),
            "expected piece Provenance: {texts:?}"
        );
        assert!(
            texts.contains(&"Action"),
            "expected piece Action: {texts:?}"
        );
        let full = tokens
            .iter()
            .find(|t| t.text == "ProvenanceAction")
            .expect("full");
        assert_eq!(full.position_length, 2);
        assert_eq!(tokens[0].text, "ProvenanceAction");
    }

    #[test]
    fn code_identifier_pure_alphanumeric_single() {
        let tokens = collect_tokens("hello");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].text, "hello");
        assert_eq!(tokens[0].position_length, 1);
        assert_eq!(tokens[0].position, 0);
    }

    #[test]
    fn code_identifier_leading_underscore() {
        let tokens = collect_tokens("_private");
        let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"_private"));
        assert!(texts.contains(&"private"));
        let full = tokens.iter().find(|t| t.text == "_private").expect("full");
        assert_eq!(full.position_length, 1);
    }

    #[test]
    fn bm25_search_finds_full_snake_case_identifier() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/verify/bayesian.rs", "fn verify_step_key() {}");
        let results = engine
            .search("verify_step_key", 10)
            .expect("search full id");
        assert!(
            !results.is_empty(),
            "BM25 must find full snake_case identifier after dual-emit"
        );

        // Dual-emit parts should still hit (DoD-2: "step_key" or "verify").
        // QueryParser ANDs dual-emitted terms, so a shorter compound query
        // "step_key" also dual-emits a full term never indexed alone when only
        // "verify_step_key" was present; single-part queries always work.
        let part_verify = engine.search("verify", 10).expect("search verify");
        assert!(!part_verify.is_empty(), "part verify should hit");

        let part_step = engine.search("step", 10).expect("search step");
        assert!(!part_step.is_empty(), "part step should hit");
    }

    #[test]
    fn search_reads_text_that_is_not_query_syntax() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/text.rs", "// the file's text encoding");
        index_doc(&engine, "src/zebra.rs", "fn zebra() {}");
        let paths = |query: &str| -> Vec<String> {
            engine
                .search(query, 10)
                .expect("no syntax error")
                .into_iter()
                .map(|r| r.path)
                .collect()
        };

        assert!(paths("a file's text encoding").contains(&"src/text.rs".to_string()));
        // The words after `)`, `/`, `[` and `word:` are still searched.
        for query in [
            "it's foo() zebra",
            "it's /health zebra",
            "it's [ zebra",
            "error: zebra",
            "it's a^ zebra",
            "the cache - zebra",
            "is it slow -- zebra",
            "why does C:/dev fail for zebra",
            "error:/health returns zebra",
            "path:/nowhere foo() zebra",
            "path:/ foo() zebra",
            r"src\zebra",
            r"C:\dev\zebra",
            "C:/dev/zebra",
            "error:zebra",
        ] {
            assert!(
                paths(query).contains(&"src/zebra.rs".to_string()),
                "query: {query:?}"
            );
        }
        // A path with a line number stays one phrase.
        assert!(paths("src/zebra.rs:42").contains(&"src/zebra.rs".to_string()));
        assert!(!paths("src/zebra.rs:42").contains(&"src/text.rs".to_string()));
        // `Type::method` alone finds the two together, not either half.
        index_doc(&engine, "src/call.rs", "fn main() { Stable::gallop(); }");
        index_doc(&engine, "src/half.rs", "fn gallop() {}");
        for query in ["Stable::gallop", "Stable::gallop()"] {
            assert_eq!(paths(query), ["src/call.rs"], "query: {query:?}");
        }
        assert!(paths("Stable::missing").is_empty());
        // An exclusion beside other words still excludes.
        for query in ["it's the file's text -zebra", "text() -(zebra)"] {
            let kept = paths(query);
            assert!(kept.contains(&"src/text.rs".to_string()), "{kept:?}");
            assert!(!kept.contains(&"src/zebra.rs".to_string()), "{kept:?}");
        }
        assert!(paths("the --zebra flag").contains(&"src/zebra.rs".to_string()));
        assert!(paths("--zebra").contains(&"src/zebra.rs".to_string()));
        // Exclusions only find neither what they exclude nor everything else,
        // and signs alone do not find everything.
        for query in ["-zebra", "NOT zebra", "NOT zebra)", "(", "*", "' \""] {
            assert!(engine.search(query, 10).is_err(), "query: {query:?}");
        }
        // The words between two apostrophes are not a phrase.
        assert!(
            paths("the user's zebra or the owner's horse").contains(&"src/zebra.rs".to_string())
        );
    }

    #[test]
    fn an_apostrophe_is_not_a_quote() {
        for (query, expected) in [
            ("a file's and a user's", "a file s and a user s"),
            (
                "the users' and owners' names",
                "the users  and owners  names",
            ),
            ("'text encoding'", "'text encoding'"),
            ("path:'src foo'", "path:'src foo'"),
            ("'the file's encoding'", "'the file s encoding'"),
            ("fn zebra", "fn zebra"),
        ] {
            assert_eq!(without_apostrophes(query), expected, "query: {query:?}");
        }
    }

    #[test]
    fn search_term_exact_finds_full_snake_case_identifier() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(&engine, "src/verify/bayesian.rs", "fn verify_step_key() {}");
        let results = engine
            .search_term_exact("verify_step_key", 5)
            .expect("search_term_exact");
        assert!(
            !results.is_empty(),
            "TermQuery full-id must hit after dual-emit"
        );
        assert!(
            results.iter().any(|r| r.path.contains("bayesian")),
            "expected bayesian path, got {:?}",
            results.iter().map(|r| &r.path).collect::<Vec<_>>()
        );
    }

    #[test]
    fn search_term_exact_finds_full_pascal_case_identifier() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        index_doc(
            &engine,
            "src/ledger/provenance.rs",
            "enum ProvenanceAction {}",
        );
        let results = engine
            .search_term_exact("ProvenanceAction", 5)
            .expect("search_term_exact");
        assert!(
            !results.is_empty(),
            "TermQuery full PascalCase id must hit after dual-emit"
        );
        assert!(
            results.iter().any(|r| r.path.contains("provenance")),
            "expected provenance path, got {:?}",
            results.iter().map(|r| &r.path).collect::<Vec<_>>()
        );
    }
}
