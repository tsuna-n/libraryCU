use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "lbc",
    version,
    about = "libraryCube - local-first developer knowledge engine",
    after_help = "Save: lbc learn / add\nFind: lbc search\nReuse: lbc ask / explain\nKnowledge workflows work offline.",
    propagate_version = true
)]
pub struct Cli {
    /// Suppress optional warnings while keeping results and errors
    #[arg(long, short = 'q', global = true)]
    pub quiet: bool,
    /// Disable color and terminal escape sequences (also honors NO_COLOR)
    #[arg(long, global = true)]
    pub no_color: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize local knowledge stores and configuration
    Setup(SetupArgs),
    /// Add a Markdown entry to your knowledge library
    Add(Box<AddArgs>),
    /// Capture a solved problem as portable local Markdown
    Learn(Box<LearnArgs>),
    /// Create or restore a local knowledge backup
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
    },
    /// Export local knowledge as a portable, checksummed bundle
    Export(ExportArgs),
    /// Import a bundle or legacy Markdown knowledge
    Import(ImportArgs),
    /// List effective knowledge entries
    List(ListArgs),
    /// Show a complete knowledge entry
    Inspect(InspectArgs),
    /// Replace the body of a writable knowledge entry
    Edit(EditArgs),
    /// Validate and rebuild the in-memory retrieval index
    Index(IndexArgs),
    /// Answer a question from retrieved local knowledge
    Ask(AskArgs),
    /// Optional: start a bounded interactive knowledge Q&A session
    Chat(ChatArgs),
    /// Inspect or clear explicitly persisted chat history
    History {
        #[command(subcommand)]
        command: HistoryCommand,
    },
    /// Inspect the current project
    Scan(ScanArgs),
    /// Explain compiler or runtime errors
    Explain(ExplainArgs),
    /// Show local guidance for a diagnostic
    Fix(FixArgs),
    /// Experimental: apply a previously saved proposal
    ApplyProposal(ApplyProposalArgs),
    /// Experimental support: restore a recorded fix if its target still matches
    Rollback(RollbackArgs),
    /// Search local technical knowledge
    Search(SearchArgs),
    /// Pack token-budgeted RAG context with citations and optional pipeline trace
    Context(ContextArgs),
    /// Inspect or link the local knowledge memory graph (backlinks, hops, hubs)
    Graph(GraphArgs),
    /// Ingest local Markdown trees, ADRs, or JSON/JSONL datasets into a collection
    Ingest(IngestArgs),
    /// Run a local offline RAG evaluation dataset (Top-1, Recall, MRR, Abstention, Latency)
    Eval(EvalArgs),
    /// Serve knowledge & RAG tools over MCP stdio (read-only by default)
    Mcp(McpArgs),
    /// Browse, search and inspect local knowledge interactively (terminal required)
    Tui(TuiArgs),
    /// Print a shell completion script
    Completions(super::commands::completions::CompletionArgs),
    /// View or modify LBC configuration
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check the LBC environment
    Doctor(DoctorArgs),
    /// Manage installable knowledge packages
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Initialize PATH/.lbc/knowledge (default: current directory)
    #[arg(long, value_name = "PATH")]
    pub project: Option<PathBuf>,
    /// Initialize without prompting for confirmation
    #[arg(long)]
    pub yes: bool,
    #[arg(long, requires = "yes")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct LearnArgs {
    /// Prefill observed problem, error code and context from a local error log
    #[arg(long, value_name = "FILE")]
    pub from: Option<PathBuf>,
    #[arg(long)]
    pub problem: Option<String>,
    #[arg(long)]
    pub cause: Option<String>,
    #[arg(long)]
    pub solution: Option<String>,
    /// A historical check to record; this command never executes it
    #[arg(long)]
    pub verification: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub language: Option<String>,
    #[arg(long)]
    pub tool: Option<String>,
    #[arg(long)]
    pub framework: Option<String>,
    #[arg(long)]
    pub error_code: Option<String>,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub symptoms: Option<String>,
    #[arg(long)]
    pub context: Option<String>,
    #[arg(long = "reference")]
    pub references: Vec<String>,
    /// Save in PATH/.lbc/knowledge (default: current directory)
    #[arg(long, conflicts_with = "user")]
    pub project: Option<PathBuf>,
    /// Save in your personal notes store
    #[arg(long)]
    pub user: bool,
    /// Save without prompts; requires --solution and either --problem or --from
    #[arg(long, requires = "solution")]
    pub yes: bool,
    /// Explicitly create a new entry even if similar knowledge exists (--yes only)
    #[arg(long = "new", requires = "yes")]
    pub create_new: bool,
    /// Machine-readable output for noninteractive capture
    #[arg(long, requires = "yes")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AddArgs {
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub title: String,
    #[arg(
        long,
        default_value = "note",
        value_parser = [
            "note",
            "concept",
            "troubleshooting",
            "decision",
            "fact",
            "preference",
            "pattern",
            "incident",
            "architecture"
        ]
    )]
    pub kind: String,
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with = "stdin",
        required_unless_present = "stdin"
    )]
    pub file: Option<PathBuf>,
    #[arg(long, conflicts_with = "file")]
    pub stdin: bool,
    /// Optional memory tier: working, project, or long-term
    #[arg(long, value_parser = ["working", "project", "long-term"])]
    pub tier: Option<String>,
    /// Optional collection/namespace (e.g. adr, docs, runbooks)
    #[arg(long)]
    pub collection: Option<String>,
    /// Mark this memory as pinned project context
    #[arg(long)]
    pub pinned: bool,
    /// Source-qualified ID superseded by this memory
    #[arg(long)]
    pub supersedes: Option<String>,
    /// Mark this memory as expiring after N days (never auto-deleted)
    #[arg(long)]
    pub expires_in_days: Option<u64>,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long = "reference")]
    pub references: Vec<String>,
    #[arg(long)]
    pub language: Option<String>,
    #[arg(long)]
    pub tool: Option<String>,
    #[arg(long)]
    pub framework: Option<String>,
    #[arg(long)]
    pub error_code: Option<String>,
    /// Store in PATH/.lbc/knowledge instead of the user notes store
    #[arg(long)]
    pub project: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum BackupCommand {
    Create(ExportArgs),
    Restore(ImportArgs),
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// New bundle file; existing files are never replaced
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    #[arg(long, default_value = ".", conflicts_with = "user")]
    pub project: PathBuf,
    /// Export personal notes instead of project knowledge
    #[arg(long)]
    pub user: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Bundle, legacy Markdown file, or knowledge directory
    #[arg(value_name = "FILE_OR_DIRECTORY")]
    pub file: PathBuf,
    #[arg(long, default_value = ".", conflicts_with = "user")]
    pub project: PathBuf,
    /// Import into personal notes instead of project knowledge
    #[arg(long)]
    pub user: bool,
    /// Permit replacement of conflicting IDs, with confirmation
    #[arg(long)]
    pub replace: bool,
    /// Confirm the displayed plan; replacement also requires --replace
    #[arg(long)]
    pub yes: bool,
    #[arg(long, requires = "yes")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum entries to return (default: all)
    #[arg(long)]
    pub limit: Option<std::num::NonZeroUsize>,
    /// Filter by memory kind (e.g. decision, fact, troubleshooting)
    #[arg(long)]
    pub kind: Option<String>,
    /// Filter by collection/namespace
    #[arg(long)]
    pub collection: Option<String>,
    /// Show only pinned memories
    #[arg(long)]
    pub pinned: bool,
    /// List only this project's knowledge, excluding shared stores
    #[arg(long)]
    pub project_only: bool,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct InspectArgs {
    pub source_id: String,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Keys: Up/Down to select, / to search, Enter to inspect, Esc to return, l to list, q or Ctrl-C to quit.\nFor scripts use lbc search/list/inspect with --json."
)]
pub struct TuiArgs {
    /// Project path containing optional knowledge documents
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
}

#[derive(Debug, Args)]
pub struct EditArgs {
    pub source_id: String,
    #[arg(long, value_name = "FILE")]
    pub file: Option<PathBuf>,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    #[arg(long)]
    pub r#override: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct IndexArgs {
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Force full re-chunking and rewrite the local incremental RAG cache
    #[arg(long, conflicts_with = "no_cache")]
    pub rebuild: bool,
    /// Show chunk, token, and incremental cache statistics
    #[arg(long)]
    pub stats: bool,
    /// Validate in memory without reading or writing the persistent cache
    #[arg(long)]
    pub no_cache: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AskArgs {
    pub question: String,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Retrieve only this project's knowledge, excluding shared stores
    #[arg(long)]
    pub project_only: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ChatArgs {
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum HistoryCommand {
    /// Show whether persistent history exists and where it is stored
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Delete the explicit persistent history file
    Clear {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// Project path to inspect
    #[arg(long, default_value = ".")]
    pub path: PathBuf,
    /// Display the project file tree
    #[arg(long)]
    pub tree: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ExplainArgs {
    /// Error log file
    #[arg(value_name = "FILE", conflicts_with = "stdin")]
    pub file: Option<PathBuf>,
    /// Explain selected text passed as one argument (for editor tasks)
    #[arg(long, conflicts_with_all = ["file", "stdin"], allow_hyphen_values = true)]
    pub text: Option<String>,
    /// Read error from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Show detailed explanation
    #[arg(long)]
    pub verbose: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Project path used for contextual evidence
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Retrieve only this project's knowledge, excluding shared stores
    #[arg(long)]
    pub project_only: bool,
}

#[derive(Debug, Args)]
pub struct FixArgs {
    /// Error log file
    #[arg(value_name = "FILE", conflicts_with = "stdin")]
    pub file: Option<PathBuf>,
    /// Read error output from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Project path containing the file reported by the diagnostic
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
}

#[derive(Debug, Args)]
pub struct RollbackArgs {
    /// Recovery ID printed by apply-proposal
    pub id: String,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ApplyProposalArgs {
    pub id: String,
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    #[arg(long, value_name = "COMMAND")]
    pub verify: Option<String>,
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600), requires = "verify")]
    pub verify_timeout: u64,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Maximum matches to return (default: 10 in text, all in JSON)
    #[arg(long)]
    pub limit: Option<std::num::NonZeroUsize>,
    /// Error code or technical keywords
    pub query: String,
    /// Project path containing optional knowledge documents
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Retrieve only this project's knowledge, excluding shared stores
    #[arg(long)]
    pub project_only: bool,
    /// Emit RAG pipeline trace diagnostics (stderr in text mode, embedded in JSON)
    #[arg(long)]
    pub trace: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ContextFormatArg {
    Markdown,
    Xml,
    Json,
}

#[derive(Debug, Args)]
pub struct ContextArgs {
    /// Query, error message, or topic to assemble RAG context for
    pub query: String,
    /// Token budget ceiling (64..=128000, default: 2000)
    #[arg(long, default_value_t = crate::knowledge::rag::DEFAULT_BUDGET_TOKENS)]
    pub max_tokens: usize,
    /// Output format: markdown, xml, or json
    #[arg(long, value_enum, default_value_t = ContextFormatArg::Markdown)]
    pub format: ContextFormatArg,
    /// Maximum chunks selected from any single document (1..=50, default: 3)
    #[arg(long, default_value_t = crate::knowledge::rag::DEFAULT_MAX_CHUNKS_PER_DOC)]
    pub max_chunks_per_doc: usize,
    /// Optional minimum RRF score floor
    #[arg(long)]
    pub min_score: Option<f32>,
    /// Disable merging adjacent chunks from the same document
    #[arg(long)]
    pub no_merge: bool,
    /// Disable near-duplicate chunk suppression
    #[arg(long)]
    pub no_dedup: bool,
    /// Emit full RAG pipeline trace (stderr for markdown/xml, JSON field for json)
    #[arg(long)]
    pub trace: bool,
    /// Bypass persistent incremental cache read/write
    #[arg(long)]
    pub no_cache: bool,
    /// Expand top seed memories with 1-hop explicit graph neighbors
    #[arg(long)]
    pub expand_graph: bool,
    /// Include pinned project memories at the top of the context pack
    #[arg(long)]
    pub include_pinned: bool,
    /// Filter retrieval to a single collection/namespace
    #[arg(long)]
    pub collection: Option<String>,
    /// Filter retrieval to a specific memory kind
    #[arg(long)]
    pub kind: Option<String>,
    /// Include expired memories (`expires_at_unix < now`)
    #[arg(long)]
    pub include_expired: bool,
    /// Project path containing optional knowledge documents
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Retrieve only this project's knowledge, excluding shared stores
    #[arg(long)]
    pub project_only: bool,
}

#[derive(Debug, Args)]
pub struct GraphArgs {
    /// Optional source-qualified ID to inspect; omit for full graph summary
    pub source_id: Option<String>,
    /// Maximum graph traversal hops (1..=3, default: 1)
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3))]
    pub hops: u8,
    /// Include inferred edges (shared error_code or >= 2 shared tags)
    #[arg(long)]
    pub inferred: bool,
    /// Add a reference link from SOURCE_ID to TARGET_SOURCE_ID
    #[arg(long, value_name = "TARGET_SOURCE_ID", conflicts_with = "supersedes")]
    pub link_to: Option<String>,
    /// Mark SOURCE_ID as superseding TARGET_SOURCE_ID
    #[arg(long, value_name = "TARGET_SOURCE_ID", conflicts_with = "link_to")]
    pub supersedes: Option<String>,
    /// Project path containing optional knowledge documents
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Restrict graph to this project's knowledge only
    #[arg(long)]
    pub project_only: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct IngestArgs {
    /// Local Markdown file, directory tree, or JSON/JSONL dataset to ingest
    #[arg(value_name = "SOURCE")]
    pub source: PathBuf,
    /// Collection/namespace label for ingested entries (default: "ingested")
    #[arg(long, default_value = "ingested")]
    pub collection: String,
    /// Default memory kind for ingested entries
    #[arg(
        long,
        default_value = "note",
        value_parser = [
            "note",
            "concept",
            "troubleshooting",
            "decision",
            "fact",
            "preference",
            "pattern",
            "incident",
            "architecture"
        ]
    )]
    pub kind: String,
    /// Optional memory tier: working, project, or long-term
    #[arg(long, value_parser = ["working", "project", "long-term"])]
    pub tier: Option<String>,
    /// Update previously ingested entries when source content changed (never overwrites manual notes)
    #[arg(long)]
    pub update: bool,
    /// Preview ingestion plan without writing any files
    #[arg(long)]
    pub dry_run: bool,
    /// Maximum source files or records to process (1..=1000, default: 250)
    #[arg(long, default_value_t = 250, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub max_items: u16,
    /// Project directory whose .lbc/knowledge store receives ingested notes
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct EvalArgs {
    /// JSON array or JSONL evaluation dataset file
    #[arg(value_name = "DATASET")]
    pub dataset: PathBuf,
    /// Token budget ceiling per query (64..=128000, default: 2000)
    #[arg(long, default_value_t = crate::knowledge::rag::DEFAULT_BUDGET_TOKENS)]
    pub max_tokens: usize,
    /// Enable 1-hop graph expansion during evaluation
    #[arg(long)]
    pub expand_graph: bool,
    /// Include pinned memories during evaluation
    #[arg(long)]
    pub include_pinned: bool,
    /// Filter evaluation to a specific collection
    #[arg(long)]
    pub collection: Option<String>,
    /// Optional CI gate: exit non-zero if Mean Reciprocal Rank falls below this value (0.0..=1.0)
    #[arg(long)]
    pub min_mrr: Option<f64>,
    /// Project path containing optional knowledge documents
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Evaluate against project knowledge only
    #[arg(long)]
    pub project_only: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Explicit project directory, fixed for the lifetime of this server
    #[arg(long, value_name = "PATH")]
    pub project: PathBuf,
    /// Exclude user notes, installed packages and built-in knowledge
    #[arg(long)]
    pub project_only: bool,
    /// Opt-in: enable safe project-scoped memory write tools (remember/update/link)
    #[arg(long)]
    pub allow_write: bool,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show the effective configuration
    Show {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Set a supported configuration value
    Set {
        /// Setting name, for example scanner.max_file_size_kb
        key: String,
        /// New setting value
        value: String,
    },
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct KnowledgeValidationArgs {
    #[arg(long, default_value = ".")]
    pub project: PathBuf,
    /// Warn when the last recorded update is older than this many days
    #[arg(long, default_value_t = 365)]
    pub max_age_days: u64,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum KnowledgeCommand {
    /// Inspect Markdown, metadata, references and dates without changing files
    Validate(KnowledgeValidationArgs),
    /// Find dated or undated knowledge that needs a review
    Review(KnowledgeValidationArgs),
    /// Install from a local directory or a bundled package (offline)
    Install {
        /// Directory containing package.toml and markdown documents
        #[arg(required_unless_present = "bundled", conflicts_with = "bundled")]
        source: Option<PathBuf>,
        /// Package name distributed with this binary; no download
        #[arg(long, value_name = "NAME")]
        bundled: Option<String>,
    },
    /// List installed packages, or available bundled packages
    List {
        #[arg(long)]
        bundled: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove an installed package after explicit confirmation with --yes
    Remove {
        /// Package name shown by `lbc knowledge list`
        name: String,
        /// Confirm deletion of this entire package, including local changes
        #[arg(long)]
        yes: bool,
    },
}
