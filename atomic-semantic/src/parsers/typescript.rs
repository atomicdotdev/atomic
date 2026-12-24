//! TypeScript / TSX / JavaScript / JSX parser for semantic analysis.
//!
//! Delegates to the existing [`TypeScriptExtractor`] which handles the full
//! tree-sitter extraction pipeline for TypeScript, TSX, JavaScript, and JSX files.

use super::{Language, LanguageParser};
use crate::entity::{Entity, Reference};
use crate::parser::TypeScriptExtractor;

/// TypeScript / JavaScript parser wrapping the existing [`TypeScriptExtractor`].
pub struct TypeScriptParser {
    extractor: TypeScriptExtractor,
    language: Language,
}

impl Default for TypeScriptParser {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeScriptParser {
    /// Create a new TypeScript parser (.ts, .mts, .cts).
    pub fn new() -> Self {
        Self {
            extractor: TypeScriptExtractor::new(),
            language: Language::TypeScript,
        }
    }

    /// Create a new TSX parser (.tsx — TypeScript with JSX).
    pub fn new_tsx() -> Self {
        Self {
            extractor: TypeScriptExtractor::new_tsx(),
            language: Language::Tsx,
        }
    }

    /// Create a new JavaScript parser (.js, .mjs, .cjs).
    ///
    /// Uses the JSX-aware grammar: React code commonly keeps JSX in plain
    /// `.js` files, and the non-JSX grammar reads `<div>` there as a type
    /// assertion, which is a syntax error for valid code. JavaScript has no
    /// `<T>expr` assertions, so nothing valid is lost.
    pub fn new_js() -> Self {
        Self {
            extractor: TypeScriptExtractor::new_tsx(),
            language: Language::JavaScript,
        }
    }

    /// Create a new JSX parser (.jsx — JavaScript with JSX).
    pub fn new_jsx() -> Self {
        Self {
            extractor: TypeScriptExtractor::new_tsx(),
            language: Language::Jsx,
        }
    }
}

impl LanguageParser for TypeScriptParser {
    fn extract_references_from_tree(
        &mut self,
        tree: &tree_sitter::Tree,
        source: &str,
        file_path: &str,
    ) -> Vec<Reference> {
        self.extractor
            .extract_references_from_tree(tree, source, file_path)
    }
    fn extract_from_tree(
        &mut self,
        tree: &tree_sitter::Tree,
        source: &str,
        file_path: &str,
    ) -> Vec<Entity> {
        self.extractor.extract_from_tree(tree, source, file_path)
    }
    fn parse_tree(&mut self, source: &str) -> Option<tree_sitter::Tree> {
        self.extractor.parse_tree(source)
    }

    fn language(&self) -> Language {
        self.language
    }

    fn extract(&mut self, source: &str, file_path: &str) -> Vec<Entity> {
        self.extractor.extract(source, file_path)
    }

    fn extract_references(&mut self, source: &str, file_path: &str) -> Vec<Reference> {
        self.extractor.extract_references(source, file_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::EntityKind;

    #[test]
    fn test_typescript_function() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export function greet(name: string): string {
    return `Hello, ${name}!`;
}
"#;
        let entities = parser.extract(source, "src/greet.ts");
        assert!(!entities.is_empty());
        let greet = entities.iter().find(|e| e.name == "greet");
        assert!(greet.is_some(), "Should find greet function");
        assert_eq!(greet.unwrap().kind, EntityKind::Function);
    }

    #[test]
    fn test_typescript_class() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export class UserService {
    private users: Map<string, string> = new Map();

    getUser(id: string): string | undefined {
        return this.users.get(id);
    }
}
"#;
        let entities = parser.extract(source, "src/user.ts");
        assert!(entities
            .iter()
            .any(|e| e.name == "UserService" && e.kind == EntityKind::Class));
    }

    #[test]
    fn test_typescript_interface() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export interface User {
    id: string;
    name: string;
    email?: string;
}
"#;
        let entities = parser.extract(source, "src/types.ts");
        assert!(entities
            .iter()
            .any(|e| e.name == "User" && e.kind == EntityKind::Interface));
    }

    #[test]
    fn test_tsx_component() {
        let mut parser = TypeScriptParser::new_tsx();
        let source = r#"
interface ButtonProps {
    label: string;
    onClick: () => void;
}

export function Button({ label, onClick }: ButtonProps) {
    return <button onClick={onClick}>{label}</button>;
}
"#;
        let entities = parser.extract(source, "components/Button.tsx");
        assert!(!entities.is_empty());
        assert!(entities.iter().any(|e| e.name == "ButtonProps"));
    }

    #[test]
    fn test_language_variant() {
        let ts = TypeScriptParser::new();
        assert_eq!(ts.language(), Language::TypeScript);

        let tsx = TypeScriptParser::new_tsx();
        assert_eq!(tsx.language(), Language::Tsx);

        let js = TypeScriptParser::new_js();
        assert_eq!(js.language(), Language::JavaScript);

        let jsx = TypeScriptParser::new_jsx();
        assert_eq!(jsx.language(), Language::Jsx);
    }

    #[test]
    fn test_javascript_esm_functions_arrows_and_calls() {
        let mut parser = TypeScriptParser::new_js();
        let source = r#"
import { loadTrack } from './tracks.mjs';
export { formatStation } from './format.mjs';

export function buildRoute(origin, destination) {
    const track = loadTrack(origin, destination);
    return normalizeTrack(track);
}

const normalizeTrack = (track) => {
    return track;
};

export const singleParamArrow = item => item.id;
"#;
        let entities = parser.extract(source, "src/route.mjs");
        assert!(entities
            .iter()
            .any(|e| e.name == "./tracks.mjs" && e.kind == EntityKind::Import));
        assert!(entities
            .iter()
            .any(|e| e.name == "./format.mjs" && e.kind == EntityKind::Import));
        assert!(entities
            .iter()
            .any(|e| { e.name == "buildRoute" && e.kind == EntityKind::Function && e.exported }));
        assert!(entities.iter().any(|e| {
            e.name == "normalizeTrack" && e.kind == EntityKind::Function && !e.exported
        }));
        assert!(entities.iter().any(|e| {
            e.name == "singleParamArrow" && e.kind == EntityKind::Function && e.exported
        }));

        let refs = parser.extract_references(source, "src/route.mjs");
        assert!(refs.iter().any(|r| r.symbol == "loadTrack"));
        assert!(refs.iter().any(|r| r.symbol == "normalizeTrack"));
    }

    #[test]
    fn test_jsx_component() {
        let mut parser = TypeScriptParser::new_jsx();
        let source = r#"
import { Badge } from './Badge.jsx';

export function StationCard({ name }) {
    return <section><Badge label={name} /></section>;
}

export const CompactCard = ({ name }) => <div>{name}</div>;
"#;
        let entities = parser.extract(source, "src/StationCard.jsx");
        assert!(entities
            .iter()
            .any(|e| e.name == "./Badge.jsx" && e.kind == EntityKind::Import));
        assert!(entities
            .iter()
            .any(|e| { e.name == "StationCard" && e.kind == EntityKind::Function && e.exported }));
        assert!(entities
            .iter()
            .any(|e| { e.name == "CompactCard" && e.kind == EntityKind::Function && e.exported }));
    }

    #[test]
    fn test_references() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
import { createUser } from './user';
const user = createUser("Alice");
console.log(user.name);
"#;
        let refs = parser.extract_references(source, "src/main.ts");
        assert!(!refs.is_empty(), "Should extract references");
    }

    #[test]
    fn test_empty_source() {
        let mut parser = TypeScriptParser::new();
        let entities = parser.extract("", "empty.ts");
        assert!(entities.is_empty());
    }

    #[test]
    fn test_enum() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export enum Status {
    Active = "active",
    Inactive = "inactive",
}
"#;
        let entities = parser.extract(source, "src/types.ts");
        assert!(entities
            .iter()
            .any(|e| e.name == "Status" && e.kind == EntityKind::Enum));
    }

    #[test]
    fn test_const() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export const MAX_RETRIES = 3;
export const API_URL = "https://api.example.com";
"#;
        let entities = parser.extract(source, "src/config.ts");
        assert!(entities.iter().any(|e| e.name == "MAX_RETRIES"));
        assert!(entities.iter().any(|e| e.name == "API_URL"));
    }

    #[test]
    fn test_type_alias() {
        let mut parser = TypeScriptParser::new();
        let source = r#"
export type UserId = string;
export type Result<T> = { ok: true; value: T } | { ok: false; error: Error };
"#;
        let entities = parser.extract(source, "src/types.ts");
        assert!(entities
            .iter()
            .any(|e| e.name == "UserId" && e.kind == EntityKind::TypeAlias));
    }
}
