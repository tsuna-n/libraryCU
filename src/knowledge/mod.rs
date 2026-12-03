pub mod bundle;
mod bundled;
pub mod document;
pub mod duplicates;
pub mod eval;
pub mod graph;
pub mod index;
pub mod ingest;
pub mod loader;
pub mod packages;
pub mod rag;
pub mod retrieval;
pub mod search;
pub mod storage;
pub mod transfer;
pub mod validation;

pub use document::{KnowledgeDocument, KnowledgeMetadata};
pub use index::{KnowledgeIndex, SearchResult};
pub use loader::{InvalidDocument, LoadReport, load_all_documents, load_documents};
pub use packages::{
    InstalledPackage, PackageManifest, data_dir, install_package, list_packages,
    package_has_integrity_manifest, remove_package, verify_package_integrity,
};
pub use retrieval::{RetrievalReport, retrieve};
pub use search::search;
pub use storage::{
    AddEntry, EditEntry, add_entry, edit_entry, inspect_entry, notes_dir, resolve_entry,
};
