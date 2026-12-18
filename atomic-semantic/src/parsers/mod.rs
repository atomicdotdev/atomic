//! Multi-language AST parsers for semantic analysis.
//!
//! Each supported language has its own submodule with a parser that implements
//! the [`LanguageParser`] trait. The [`ParserRegistry`] provides a single entry
//! point for extracting entities from any supported file.
//!
//! # Architecture
//!
//! ```text
//! parsers/
//! ├── mod.rs          # LanguageParser trait, ParserRegistry, Language detection
//! ├── typescript.rs   # TypeScript / TSX via tree-sitter-typescript
//! ├── python.rs       # Python via tree-sitter-python
//! ├── rust.rs         # Rust via tree-sitter-rust
//! ├── go.rs           # Go via tree-sitter-go
//! └── java.rs         # Java via tree-sitter-java
//! ```
//!
//! # Adding a new language
//!
//! 1. Add the `tree-sitter-{lang}` crate to `Cargo.toml`
//! 2. Create `parsers/{lang}.rs` implementing [`LanguageParser`]
//! 3. Add the language variant to [`Language`]
//! 4. Register the parser in [`ParserRegistry::new`]
//!
//! # Example
//!
//! ```rust,ignore
//! use crate::semantic::parsers::ParserRegistry;
//!
//! let mut registry = ParserRegistry::new();
//!
//! let entities = registry.extract("src/auth.ts", source_code);
//! let refs = registry.extract_references("main.py", source_code);
//!
//! if registry.is_supported("lib.rs") {
//!     println!("Rust is supported!");
//! }
//! ```

pub mod cpp;
pub mod go;
pub mod java;
pub mod python;
pub mod rust;
pub mod swift;
pub mod typescript;

use crate::entity::{Entity, Reference};
use std::collections::HashMap;
use std::fmt;

// ═══════════════════════════════════════════════════════════════════════
// Language — supported programming languages
// ═══════════════════════════════════════════════════════════════════════

/// A programming language supported for AST extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// TypeScript (.ts, .mts, .cts)
    TypeScript,
    /// TypeScript with JSX (.tsx)
    Tsx,
    /// JavaScript (.js, .mjs, .cjs)
    JavaScript,
    /// JavaScript with JSX (.jsx)
    Jsx,
    /// Python (.py, .pyi)
    Python,
    /// Rust (.rs)
    Rust,
    /// Go (.go)
    Go,
    /// Java (.java)
    Java,
    /// C++ (.cpp, .cc, .cxx, .hpp, .hxx, .h)
    Cpp,
    /// C (.c)
    C,
    /// Swift (.swift)
    Swift,
}

impl Language {
    /// Detect language from a file path extension.
    ///
    /// Returns `None` for unsupported or unknown file types.
    pub fn detect(path: &str) -> Option<Self> {
        let lower = path.to_ascii_lowercase();

        if lower.ends_with(".tsx") {
            Some(Language::Tsx)
        } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
            Some(Language::TypeScript)
        } else if lower.ends_with(".jsx") {
            Some(Language::Jsx)
        } else if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
            Some(Language::JavaScript)
        } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
            Some(Language::Python)
        } else if lower.ends_with(".rs") {
            Some(Language::Rust)
        } else if lower.ends_with(".go") {
            Some(Language::Go)
        } else if lower.ends_with(".java") {
            Some(Language::Java)
        } else if lower.ends_with(".cpp")
            || lower.ends_with(".cc")
            || lower.ends_with(".cxx")
            || lower.ends_with(".hpp")
            || lower.ends_with(".hxx")
        {
            Some(Language::Cpp)
        } else if lower.ends_with(".h") {
            // .h could be C or C++ — default to C++ as it's a superset
            Some(Language::Cpp)
        } else if lower.ends_with(".c") {
            Some(Language::C)
        } else if lower.ends_with(".swift") {
            Some(Language::Swift)
        } else {
            None
        }
    }

    /// Returns the human-readable language name.
    pub fn name(&self) -> &'static str {
        match self {
            Language::TypeScript => "TypeScript",
            Language::Tsx => "TSX",
            Language::JavaScript => "JavaScript",
            Language::Jsx => "JSX",
            Language::Python => "Python",
            Language::Rust => "Rust",
            Language::Go => "Go",
            Language::Java => "Java",
            Language::Cpp => "C++",
            Language::C => "C",
            Language::Swift => "Swift",
        }
    }

    /// Returns the file extensions associated with this language.
    pub fn extensions(&self) -> &'static [&'static str] {
        match self {
            Language::TypeScript => &[".ts", ".mts", ".cts"],
            Language::Tsx => &[".tsx"],
            Language::JavaScript => &[".js", ".mjs", ".cjs"],
            Language::Jsx => &[".jsx"],
            Language::Python => &[".py", ".pyi"],
            Language::Rust => &[".rs"],
            Language::Go => &[".go"],
            Language::Java => &[".java"],
            Language::Cpp => &[".cpp", ".cc", ".cxx", ".hpp", ".hxx", ".h"],
            Language::C => &[".c"],
            Language::Swift => &[".swift"],
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Check if a file path is supported for AST extraction.
pub fn is_supported(path: &str) -> bool {
    Language::detect(path).is_some()
}

/// All supported file extensions across all languages.
pub const ALL_EXTENSIONS: &[&str] = &[
    ".ts", ".mts", ".cts", ".tsx", ".js", ".mjs", ".cjs", ".jsx", ".py", ".pyi", ".rs", ".go",
    ".java", ".cpp", ".cc", ".cxx", ".hpp", ".hxx", ".h", ".c", ".swift",
];

// ═══════════════════════════════════════════════════════════════════════
// LanguageParser — trait that each language parser implements
// ═══════════════════════════════════════════════════════════════════════

/// Trait for language-specific AST entity extraction.
///
/// Each language parser implements this trait, providing entity extraction
/// (functions, classes, interfaces, etc.) and optionally reference extraction
/// (function calls, variable usages).
///
/// # Implementation Notes
///
/// - Parsers are **stateful** (they hold a `tree_sitter::Parser` instance).
///   Create one per thread or per request, not globally.
/// - `extract()` should be fast (~5ms for a typical source file).
/// - `extract_references()` may be slower and is optional for display.
/// - Entity names should be the *simple* name (e.g., `greet`, not `module.greet`).
/// - Line numbers are 1-based (matching editor conventions).
pub trait LanguageParser: Send {
    /// The language this parser handles.
    fn language(&self) -> Language;

    /// Parse a full source file for structural inspection. Error nodes remain
    /// visible; callers must not treat a recovered syntax tree as a clean parse.
    /// External entity-only parsers can leave this unsupported.
    fn parse_tree(&mut self, _source: &str) -> Option<tree_sitter::Tree> {
        None
    }

    /// Extract AST entities (functions, classes, etc.) from source code.
    ///
    /// # Arguments
    ///
    /// * `source` - The source code text.
    /// * `file_path` - The file path (for Entity.file field).
    ///
    /// # Returns
    ///
    /// A list of entities found in the source code.
    fn extract(&mut self, source: &str, file_path: &str) -> Vec<Entity>;

    /// Reuse a registered grammar's tree when enriching existing entities.
    /// Entity-only adapters may fall back to their ordinary extraction path.
    fn extract_from_tree(
        &mut self,
        _tree: &tree_sitter::Tree,
        source: &str,
        file_path: &str,
    ) -> Vec<Entity> {
        self.extract(source, file_path)
    }

    /// Extract references (function calls, variable usages) from source code.
    ///
    /// The default implementation returns an empty list. Languages that
    /// support reference extraction should override this.
    ///
    /// # Arguments
    ///
    /// * `source` - The source code text.
    /// * `file_path` - The file path (for Reference.file field).
    ///
    /// # Returns
    ///
    /// A list of references found in the source code.
    fn extract_references(&mut self, source: &str, file_path: &str) -> Vec<Reference> {
        let _ = (source, file_path);
        Vec::new()
    }

    /// Visit references without reparsing. The tree must use this parser's
    /// configured grammar and correspond to `source`.
    fn extract_references_from_tree(
        &mut self,
        _tree: &tree_sitter::Tree,
        source: &str,
        path: &str,
    ) -> Vec<Reference> {
        self.extract_references(source, path)
    }
}

// ═══════════════════════════════════════════════════════════════════════
// ParserRegistry — unified entry point for all languages
// ═══════════════════════════════════════════════════════════════════════

/// Registry of language parsers.
///
/// Provides a single entry point for extracting entities from any supported
/// file. Registered grammar instances are reused across source requests.
///
/// # Thread Safety
///
/// `ParserRegistry` is NOT `Send`/`Sync` because tree-sitter parsers are
/// stateful. Create one per thread or per request.
///
/// # Example
///
/// ```rust,ignore
/// let mut registry = ParserRegistry::new();
///
/// // Automatically selects the right parser based on file extension
/// let entities = registry.extract("src/auth.ts", ts_source);
/// let entities = registry.extract("main.py", py_source);
/// let entities = registry.extract("lib.rs", rs_source);
/// let entities = registry.extract("main.go", go_source);
/// let entities = registry.extract("App.java", java_source);
/// ```
pub struct ParserRegistry {
    parsers: HashMap<Language, Box<dyn LanguageParser>>,
}

impl ParserRegistry {
    /// Convenience adapter for consumers supplying an in-memory source corpus.
    pub fn analyze_sources(&mut self, sources: &[(String, String)]) -> crate::source::SourceSet {
        let mut result = crate::source::SourceSet {
            paths: sources.iter().map(|(path, _)| path.clone()).collect(),
            complete: true,
            paths_complete: true,
            ..Default::default()
        };
        let unique: std::collections::BTreeSet<_> = result.paths.iter().collect();
        if unique.len() != result.paths.len() {
            result.complete = false;
            result.gaps.push("Duplicate semantic source paths".into());
            return result;
        }
        for (path, source) in sources {
            match self.analyze_source(path, source) {
                Ok(file) => result.files.push(file),
                Err(error) => {
                    result.complete = false;
                    result.gaps.push(format!("{path}: {error}"));
                }
            }
        }
        result
    }
    /// Shared source context for search, callers and review. Qualified targets,
    /// receivers and lexical owners are retained instead of flattened names.
    pub fn analyze_source(
        &mut self,
        path: &str,
        source: &str,
    ) -> Result<crate::source::SourceAnalysis, String> {
        if source.len() > crate::MAX_SOURCE_BYTES || source.contains('\0') {
            return Err("Semantic source exceeds byte limit or is binary".into());
        }
        let language = Language::detect(path).ok_or("Unsupported semantic source language")?;
        let parser = self
            .parsers
            .get_mut(&language)
            .ok_or("No registered semantic parser")?;
        let tree = parser
            .parse_tree(source)
            .ok_or("No registered semantic syntax tree")?;
        crate::source::SourceAnalysis::from_tree(path, source, language, &tree, || {
            parser.extract_from_tree(&tree, source, path)
        })
    }
    /// Create a new registry with all supported language parsers.
    pub fn new() -> Self {
        let mut parsers: HashMap<Language, Box<dyn LanguageParser>> = HashMap::new();

        parsers.insert(
            Language::TypeScript,
            Box::new(typescript::TypeScriptParser::new()),
        );
        parsers.insert(
            Language::Tsx,
            Box::new(typescript::TypeScriptParser::new_tsx()),
        );
        parsers.insert(
            Language::JavaScript,
            Box::new(typescript::TypeScriptParser::new_js()),
        );
        parsers.insert(
            Language::Jsx,
            Box::new(typescript::TypeScriptParser::new_jsx()),
        );
        parsers.insert(Language::Python, Box::new(python::PythonParser::new()));
        parsers.insert(Language::Rust, Box::new(rust::RustParser::new()));
        parsers.insert(Language::Go, Box::new(go::GoParser::new()));
        parsers.insert(Language::Java, Box::new(java::JavaParser::new()));
        parsers.insert(Language::Cpp, Box::new(cpp::CppParser::new()));
        parsers.insert(Language::C, Box::new(cpp::CppParser::new_c()));
        parsers.insert(Language::Swift, Box::new(swift::SwiftParser::new()));

        Self { parsers }
    }

    /// Check if a file path is supported.
    pub fn is_supported(&self, path: &str) -> bool {
        Language::detect(path)
            .map(|lang| self.parsers.contains_key(&lang))
            .unwrap_or(false)
    }

    /// Detect the language for a file path.
    pub fn detect_language(&self, path: &str) -> Option<Language> {
        Language::detect(path)
    }

    /// Parse with the existing registered language parser. `None` means an
    /// unsupported language/parser or parsing failure, not a clean file.
    pub fn parse_tree(&mut self, file_path: &str, source: &str) -> Option<tree_sitter::Tree> {
        let language = Language::detect(file_path)?;
        self.parsers.get_mut(&language)?.parse_tree(source)
    }

    /// Extract entities from a source file.
    ///
    /// Automatically selects the right parser based on the file extension.
    /// Returns an empty list if the language is not supported.
    pub fn extract(&mut self, file_path: &str, source: &str) -> Vec<Entity> {
        let language = match Language::detect(file_path) {
            Some(l) => l,
            None => return Vec::new(),
        };

        match self.parsers.get_mut(&language) {
            Some(parser) => parser.extract(source, file_path),
            None => Vec::new(),
        }
    }

    /// Extract references from a source file.
    ///
    /// Automatically selects the right parser based on the file extension.
    /// Returns an empty list if the language is not supported or doesn't
    /// implement reference extraction.
    pub fn extract_references(&mut self, file_path: &str, source: &str) -> Vec<Reference> {
        let language = match Language::detect(file_path) {
            Some(l) => l,
            None => return Vec::new(),
        };

        let Some(parser) = self.parsers.get_mut(&language) else {
            return vec![];
        };
        let Some(tree) = parser.parse_tree(source) else {
            return parser.extract_references(source, file_path);
        };
        if source.len() > crate::MAX_SOURCE_BYTES {
            return vec![];
        }
        let Ok(analysis) =
            crate::source::SourceAnalysis::from_tree(file_path, source, language, &tree, || {
                parser.extract_from_tree(&tree, source, file_path)
            })
        else {
            return vec![];
        };
        let mut references = parser.extract_references_from_tree(&tree, source, file_path);
        let calls: std::collections::BTreeMap<_, _> = analysis
            .calls
            .iter()
            .map(|call| ((call.location.start_line, call.column), call))
            .collect();
        for reference in &mut references {
            if let Some(call) = calls.get(&(reference.line, reference.column.unwrap_or(0))) {
                reference.call = Some(crate::entity::CallContext {
                    target: call.expression.clone(),
                    receiver: call.receiver.clone(),
                    caller: call.caller.clone(),
                    arguments: call.arguments,
                });
            }
        }
        references
    }

    /// Get a list of all supported languages.
    pub fn supported_languages(&self) -> Vec<Language> {
        self.parsers.keys().copied().collect()
    }
}

impl Default for ParserRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ParserRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let langs: Vec<&str> = self.parsers.keys().map(|l| l.name()).collect();
        f.debug_struct("ParserRegistry")
            .field("languages", &langs)
            .finish()
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_and_reference_context_reuse_one_registered_tree_per_request() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        struct Counted {
            inner: rust::RustParser,
            parses: Arc<AtomicUsize>,
            entities: Arc<AtomicUsize>,
            references: Arc<AtomicUsize>,
        }
        impl LanguageParser for Counted {
            fn language(&self) -> Language {
                Language::Rust
            }
            fn parse_tree(&mut self, source: &str) -> Option<tree_sitter::Tree> {
                self.parses.fetch_add(1, Ordering::Relaxed);
                self.inner.parse_tree(source)
            }
            fn extract(&mut self, _: &str, _: &str) -> Vec<Entity> {
                panic!("shared source analysis must not reparse through extract")
            }
            fn extract_from_tree(
                &mut self,
                tree: &tree_sitter::Tree,
                source: &str,
                path: &str,
            ) -> Vec<Entity> {
                self.entities.fetch_add(1, Ordering::Relaxed);
                self.inner.extract_from_tree(tree, source, path)
            }
            fn extract_references(&mut self, _: &str, _: &str) -> Vec<Reference> {
                panic!("shared references must not reparse")
            }
            fn extract_references_from_tree(
                &mut self,
                tree: &tree_sitter::Tree,
                source: &str,
                path: &str,
            ) -> Vec<Reference> {
                self.references.fetch_add(1, Ordering::Relaxed);
                self.inner.extract_references_from_tree(tree, source, path)
            }
        }
        let (parses, entities, references) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut registry = ParserRegistry::new();
        registry.parsers.insert(
            Language::Rust,
            Box::new(Counted {
                inner: rust::RustParser::new(),
                parses: parses.clone(),
                entities: entities.clone(),
                references: references.clone(),
            }),
        );
        let source = "fn target() {} fn consumer() { target(); }";
        assert_eq!(
            registry
                .analyze_source("lib.rs", source)
                .unwrap()
                .symbols
                .len(),
            2
        );
        assert!(registry
            .extract_references("lib.rs", source)
            .iter()
            .any(|reference| reference
                .call
                .as_ref()
                .is_some_and(|call| call.target == "target")));
        assert_eq!(parses.load(Ordering::Relaxed), 2);
        assert_eq!(entities.load(Ordering::Relaxed), 2);
        assert_eq!(references.load(Ordering::Relaxed), 1);
    }

    // ── Language detection ──────────────────────────────────────────

    #[test]
    fn test_detect_typescript() {
        assert_eq!(Language::detect("src/auth.ts"), Some(Language::TypeScript));
        assert_eq!(
            Language::detect("lib/utils.mts"),
            Some(Language::TypeScript)
        );
        assert_eq!(
            Language::detect("lib/utils.cts"),
            Some(Language::TypeScript)
        );
    }

    #[test]
    fn test_detect_tsx() {
        assert_eq!(
            Language::detect("components/Button.tsx"),
            Some(Language::Tsx)
        );
    }

    #[test]
    fn test_detect_javascript() {
        assert_eq!(Language::detect("src/app.js"), Some(Language::JavaScript));
        assert_eq!(
            Language::detect("lib/router.mjs"),
            Some(Language::JavaScript)
        );
        assert_eq!(
            Language::detect("config/build.cjs"),
            Some(Language::JavaScript)
        );
        assert_eq!(Language::detect("src/APP.MJS"), Some(Language::JavaScript));
    }

    #[test]
    fn test_detect_jsx() {
        assert_eq!(
            Language::detect("components/Card.jsx"),
            Some(Language::Jsx)
        );
        assert_eq!(
            Language::detect("components/CARD.JSX"),
            Some(Language::Jsx)
        );
    }

    #[test]
    fn test_detect_python() {
        assert_eq!(Language::detect("main.py"), Some(Language::Python));
        assert_eq!(Language::detect("types.pyi"), Some(Language::Python));
        assert_eq!(Language::detect("src/utils.py"), Some(Language::Python));
    }

    #[test]
    fn test_detect_rust() {
        assert_eq!(Language::detect("src/main.rs"), Some(Language::Rust));
        assert_eq!(Language::detect("lib.rs"), Some(Language::Rust));
    }

    #[test]
    fn test_detect_go() {
        assert_eq!(Language::detect("main.go"), Some(Language::Go));
        assert_eq!(Language::detect("pkg/auth/handler.go"), Some(Language::Go));
    }

    #[test]
    fn test_detect_java() {
        assert_eq!(Language::detect("Main.java"), Some(Language::Java));
        assert_eq!(
            Language::detect("src/com/example/App.java"),
            Some(Language::Java)
        );
    }

    #[test]
    fn test_detect_cpp() {
        assert_eq!(Language::detect("main.cpp"), Some(Language::Cpp));
        assert_eq!(Language::detect("lib.cc"), Some(Language::Cpp));
        assert_eq!(Language::detect("util.cxx"), Some(Language::Cpp));
        assert_eq!(Language::detect("header.hpp"), Some(Language::Cpp));
        assert_eq!(Language::detect("header.hxx"), Some(Language::Cpp));
        assert_eq!(Language::detect("header.h"), Some(Language::Cpp));
    }

    #[test]
    fn test_detect_c() {
        assert_eq!(Language::detect("main.c"), Some(Language::C));
        assert_eq!(Language::detect("src/util.c"), Some(Language::C));
    }

    #[test]
    fn test_detect_unsupported() {
        assert_eq!(Language::detect("README.md"), None);
        assert_eq!(Language::detect("Cargo.toml"), None);
        assert_eq!(Language::detect("image.png"), None);
        assert_eq!(Language::detect("style.css"), None);
        assert_eq!(Language::detect(""), None);
    }

    #[test]
    fn test_detect_case_insensitive() {
        assert_eq!(Language::detect("FILE.PY"), Some(Language::Python));
        assert_eq!(Language::detect("Main.JAVA"), Some(Language::Java));
        assert_eq!(Language::detect("lib.RS"), Some(Language::Rust));
    }

    #[test]
    fn test_is_supported() {
        assert!(is_supported("main.ts"));
        assert!(is_supported("main.js"));
        assert!(is_supported("main.mjs"));
        assert!(is_supported("main.cjs"));
        assert!(is_supported("App.jsx"));
        assert!(is_supported("main.py"));
        assert!(is_supported("main.rs"));
        assert!(is_supported("main.go"));
        assert!(is_supported("Main.java"));
        assert!(is_supported("main.cpp"));
        assert!(is_supported("main.c"));
        assert!(is_supported("header.h"));
        assert!(!is_supported("README.md"));
    }

    // ── Language metadata ──────────────────────────────────────────

    #[test]
    fn test_language_name() {
        assert_eq!(Language::TypeScript.name(), "TypeScript");
        assert_eq!(Language::Tsx.name(), "TSX");
        assert_eq!(Language::JavaScript.name(), "JavaScript");
        assert_eq!(Language::Jsx.name(), "JSX");
        assert_eq!(Language::Python.name(), "Python");
        assert_eq!(Language::Rust.name(), "Rust");
        assert_eq!(Language::Go.name(), "Go");
        assert_eq!(Language::Java.name(), "Java");
        assert_eq!(Language::Cpp.name(), "C++");
        assert_eq!(Language::C.name(), "C");
    }

    #[test]
    fn test_language_extensions() {
        assert!(Language::TypeScript.extensions().contains(&".ts"));
        assert!(Language::JavaScript.extensions().contains(&".js"));
        assert!(Language::JavaScript.extensions().contains(&".mjs"));
        assert!(Language::JavaScript.extensions().contains(&".cjs"));
        assert!(Language::Jsx.extensions().contains(&".jsx"));
        assert!(Language::Python.extensions().contains(&".py"));
        assert!(Language::Rust.extensions().contains(&".rs"));
        assert!(Language::Go.extensions().contains(&".go"));
        assert!(Language::Java.extensions().contains(&".java"));
        assert!(Language::Cpp.extensions().contains(&".cpp"));
        assert!(Language::C.extensions().contains(&".c"));
    }

    #[test]
    fn test_language_display() {
        assert_eq!(format!("{}", Language::Python), "Python");
        assert_eq!(format!("{}", Language::Rust), "Rust");
        assert_eq!(format!("{}", Language::JavaScript), "JavaScript");
        assert_eq!(format!("{}", Language::Jsx), "JSX");
    }

    // ── ParserRegistry ─────────────────────────────────────────────

    #[test]
    fn test_registry_has_all_languages() {
        let registry = ParserRegistry::new();
        let langs = registry.supported_languages();
        assert!(langs.contains(&Language::TypeScript));
        assert!(langs.contains(&Language::Tsx));
        assert!(langs.contains(&Language::JavaScript));
        assert!(langs.contains(&Language::Jsx));
        assert!(langs.contains(&Language::Python));
        assert!(langs.contains(&Language::Rust));
        assert!(langs.contains(&Language::Go));
        assert!(langs.contains(&Language::Java));
        assert!(langs.contains(&Language::Cpp));
        assert!(langs.contains(&Language::C));
        assert!(langs.contains(&Language::Swift));
        assert_eq!(langs.len(), 11);
    }

    #[test]
    fn test_registry_is_supported() {
        let registry = ParserRegistry::new();
        assert!(registry.is_supported("main.ts"));
        assert!(registry.is_supported("main.js"));
        assert!(registry.is_supported("main.mjs"));
        assert!(registry.is_supported("main.cjs"));
        assert!(registry.is_supported("App.jsx"));
        assert!(registry.is_supported("main.py"));
        assert!(registry.is_supported("main.rs"));
        assert!(registry.is_supported("main.go"));
        assert!(registry.is_supported("Main.java"));
        assert!(registry.is_supported("main.cpp"));
        assert!(registry.is_supported("main.c"));
        assert!(!registry.is_supported("README.md"));
    }

    #[test]
    fn test_registry_detect_language() {
        let registry = ParserRegistry::new();
        assert_eq!(
            registry.detect_language("auth.ts"),
            Some(Language::TypeScript)
        );
        assert_eq!(
            registry.detect_language("server.mjs"),
            Some(Language::JavaScript)
        );
        assert_eq!(
            registry.detect_language("config.cjs"),
            Some(Language::JavaScript)
        );
        assert_eq!(
            registry.detect_language("util.js"),
            Some(Language::JavaScript)
        );
        assert_eq!(registry.detect_language("Card.jsx"), Some(Language::Jsx));
        assert_eq!(registry.detect_language("main.py"), Some(Language::Python));
        assert_eq!(registry.detect_language("lib.rs"), Some(Language::Rust));
        assert_eq!(registry.detect_language("main.go"), Some(Language::Go));
        assert_eq!(registry.detect_language("App.java"), Some(Language::Java));
        assert_eq!(registry.detect_language("main.cpp"), Some(Language::Cpp));
        assert_eq!(registry.detect_language("util.c"), Some(Language::C));
        assert_eq!(registry.detect_language("style.css"), None);
    }

    #[test]
    fn test_registry_extract_unsupported_returns_empty() {
        let mut registry = ParserRegistry::new();
        let entities = registry.extract("README.md", "# Hello");
        assert!(entities.is_empty());
    }

    #[test]
    fn test_registry_extract_references_unsupported_returns_empty() {
        let mut registry = ParserRegistry::new();
        let refs = registry.extract_references("README.md", "# Hello");
        assert!(refs.is_empty());
    }

    #[test]
    fn test_registry_debug() {
        let registry = ParserRegistry::new();
        let debug = format!("{:?}", registry);
        assert!(debug.contains("ParserRegistry"));
    }

    // ── Cross-language extraction ──────────────────────────────────

    #[test]
    fn test_extract_typescript() {
        let mut registry = ParserRegistry::new();
        let source = "export function greet(name: string): string { return `Hello, ${name}!`; }";
        let entities = registry.extract("src/greet.ts", source);
        assert!(!entities.is_empty());
        assert!(entities.iter().any(|e| e.name == "greet"));
    }

    #[test]
    fn test_extract_python() {
        let mut registry = ParserRegistry::new();
        let source = "def greet(name: str) -> str:\n    return f'Hello, {name}!'\n\nclass UserService:\n    pass\n";
        let entities = registry.extract("main.py", source);
        assert!(!entities.is_empty());
        assert!(
            entities.iter().any(|e| e.name == "greet"),
            "Should find greet function, got: {:?}",
            entities.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_extract_rust() {
        let mut registry = ParserRegistry::new();
        let source = "pub fn greet(name: &str) -> String {\n    format!(\"Hello, {}!\", name)\n}\n\npub struct User {\n    name: String,\n}\n";
        let entities = registry.extract("src/lib.rs", source);
        assert!(!entities.is_empty());
        assert!(
            entities.iter().any(|e| e.name == "greet"),
            "Should find greet function, got: {:?}",
            entities.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_extract_go() {
        let mut registry = ParserRegistry::new();
        let source = "package main\n\nfunc Greet(name string) string {\n\treturn \"Hello, \" + name\n}\n\ntype User struct {\n\tName string\n}\n";
        let entities = registry.extract("main.go", source);
        assert!(!entities.is_empty());
        assert!(
            entities.iter().any(|e| e.name == "Greet"),
            "Should find Greet function, got: {:?}",
            entities.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_extract_java() {
        let mut registry = ParserRegistry::new();
        let source = "public class UserService {\n    public String greet(String name) {\n        return \"Hello, \" + name;\n    }\n}\n";
        let entities = registry.extract("UserService.java", source);
        assert!(!entities.is_empty());
        assert!(
            entities.iter().any(|e| e.name == "UserService"),
            "Should find UserService class, got: {:?}",
            entities.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_extract_empty_source() {
        let mut registry = ParserRegistry::new();
        for path in &[
            "empty.ts",
            "empty.js",
            "empty.mjs",
            "empty.cjs",
            "empty.jsx",
            "empty.py",
            "empty.rs",
            "empty.go",
            "Empty.java",
            "empty.cpp",
            "empty.c",
        ] {
            let entities = registry.extract(path, "");
            assert!(
                entities.is_empty(),
                "{} should produce no entities for empty source",
                path
            );
        }
    }
}
