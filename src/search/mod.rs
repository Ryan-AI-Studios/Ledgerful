pub mod code_tokenizer;
pub mod definition_line;
pub mod encoding;
pub mod format_stamp;
pub mod rebuild;
pub mod regex_filter;
// Only the Windows engine wraps its directory; the retry policy and its tests
// compile everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod retrying_directory;
pub mod stream_indexer;
pub mod tantivy_engine;
pub mod trigram;

#[cfg(test)]
mod perf_gate;

pub use format_stamp::{needs_format_rebuild, write_stamp};
pub use rebuild::rebuild_tantivy_index;
pub use regex_filter::{
    REGEX_CANDIDATE_CAP, RegexCandidateSource, RegexFilter, RegexMatch, RegexSearchResult,
};
pub use stream_indexer::StreamIndexer;
pub(crate) use tantivy_engine::normalize_search_path;
pub use tantivy_engine::{SearchResult, TantivySearchEngine};
