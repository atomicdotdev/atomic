//! `atomic vault new <k>` — create an instance of a registered kind.
//!
//! The instance is validated against the kind's spec (field types, enum
//! values, required fields, refs that must resolve) before anything is
//! written; on any violation nothing is written and the command exits 2.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;

use clap::Parser;
use serde_json::{Map, Value};

use atomic_canonical::kind_spec::{
    apply_defaults, parse_set_value, BaseType, KindViolation, KindViolationCode,
};
use atomic_repository::{
    check_instance, kind_definition_path, kind_instance_path, mint_kind_uid,
    render_frontmatter_document, InstanceCheck, KindRefResolver, KindSource, KindStatus,
};

use super::kind::init::{ingest, write_new_file};
use super::kind::{
    display_path, display_text, kind_not_found, open_for_write, record_hint, validation_failed,
};
use crate::commands::{ensure_vault_exists, Command};
use crate::error::{CliError, CliResult};
use crate::output::{error, success, warning};

/// Create an instance of a user-defined kind.
///
/// Field values are checked against the kind's definition before the file
/// is written; on any violation nothing is written. The file is ingested
/// into the vault index but not recorded.
#[derive(Parser, Debug)]
#[command(name = "new")]
pub struct New {
    /// The kind to create an instance of, as listed by `atomic vault kind list`.
    pub kind: String,

    /// The instance title.
    #[arg(long)]
    pub title: Option<String>,

    /// Set a declared field: `--set status=accepted`. List fields take a
    /// comma-separated value. Repeat for each field; unset fields get their
    /// declared default.
    #[arg(long = "set", value_name = "FIELD=VALUE")]
    pub set: Vec<String>,

    /// Read the instance body from a file.
    #[arg(long, value_name = "FILE", conflicts_with = "body_stdin")]
    pub body_file: Option<PathBuf>,

    /// Read the instance body from stdin.
    #[arg(long)]
    pub body_stdin: bool,

    /// Emit JSON instead of the human summary: on success
    /// `{"written": true, "uid", "kind", "kg_id", "file"}`, where `kg_id` is
    /// null while this clone has no project identity; on failure
    /// `{"written": false, "kind", ...}` with either `violations` (the
    /// instance does not conform; each has the `code`, `field` and `message`
    /// that `atomic vault kind validate --json` gives) or `error` (anything else).
    #[arg(long)]
    pub json: bool,

    #[arg(skip)]
    progress: JsonProgress,
}

/// What `--json` output a run has produced so far, so that every failure is
/// reported as exactly one JSON object.
#[derive(Debug, Default)]
struct JsonProgress {
    /// A failure object has already been printed.
    reported: Cell<bool>,
    /// The file written before a later step failed.
    written: RefCell<Option<String>>,
}

/// One reason the instance cannot be written.
#[derive(Debug, serde::Serialize)]
struct Rejection {
    /// A `KindViolationCode` or `KindProblemCode`.
    code: &'static str,
    field: Option<String>,
    message: String,
}

impl From<KindViolation> for Rejection {
    fn from(v: KindViolation) -> Self {
        Rejection {
            code: v.code.as_str(),
            field: v.field,
            message: v.message,
        }
    }
}

impl New {
    fn read_body(&self) -> CliResult<String> {
        let mut body = if let Some(path) = &self.body_file {
            std::fs::read_to_string(path).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => CliError::FileNotFound { path: path.clone() },
                _ => CliError::Io(e),
            })?
        } else if self.body_stdin {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        } else {
            String::new()
        };
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        Ok(body)
    }

    /// Print why nothing was written and return the exit-2 error.
    fn reject(&self, rejections: &[Rejection]) -> CliError {
        if self.json {
            self.progress.reported.set(true);
            let out = serde_json::json!({
                "kind": self.kind,
                "written": false,
                "violations": rejections,
            });
            println!("{out}");
        } else {
            for r in rejections {
                match &r.field {
                    Some(field) => eprintln!(
                        "{} {}: {}",
                        error("✗"),
                        display_text(field),
                        display_text(&r.message)
                    ),
                    None => eprintln!("{} {}", error("✗"), display_text(&r.message)),
                }
            }
            eprintln!("Nothing was written.");
        }
        validation_failed(format!(
            "the new {} instance does not conform ({} problem(s))",
            self.kind,
            rejections.len()
        ))
    }
}

impl Command for New {
    fn run(&self) -> CliResult<()> {
        let result = self.create();
        if let Err(e) = &result {
            if self.json && !self.progress.reported.get() {
                let written = self.progress.written.borrow();
                let mut out = serde_json::json!({
                    "kind": self.kind,
                    "written": written.is_some(),
                    "error": {
                        "message": e.to_string(),
                        "exit_code": e.exit_code(),
                    },
                });
                if let Some(file) = written.as_deref() {
                    out["file"] = Value::String(file.to_string());
                }
                println!("{out}");
            }
        }
        result
    }
}

impl New {
    fn create(&self) -> CliResult<()> {
        // Before the repository is opened: the body may come from a pipe, and
        // an `atomic` command writing to it needs the database this would hold.
        let body = self.read_body()?;
        let repo = open_for_write()?;
        let registry = repo
            .kind_registry(&KindSource::WorkingCopy)
            .map_err(CliError::Repository)?;
        let entry = registry
            .get(&self.kind)
            .ok_or_else(|| kind_not_found(&repo, &KindSource::WorkingCopy, &self.kind))?;
        let spec = match &entry.definition.status {
            KindStatus::Registered(spec) => spec,
            KindStatus::Invalid(problems) => {
                let def = display_path(&entry.definition.def_path);
                let err = validation_failed(format!(
                    "kind '{}' is not registered until {def} is fixed; nothing was written",
                    self.kind
                ));
                if self.json {
                    self.progress.reported.set(true);
                    let out = serde_json::json!({
                        "kind": self.kind,
                        "written": false,
                        "error": {
                            "message": err.to_string(),
                            "exit_code": err.exit_code(),
                            "problems": problems,
                        },
                    });
                    println!("{out}");
                } else {
                    for p in problems {
                        eprintln!("{} {def}: {}", error("✗"), display_text(p));
                    }
                }
                return Err(err);
            }
        };

        // Coerce every --set before touching anything.
        let mut fm = Map::new();
        let mut rejections = Vec::new();
        let mut seen = BTreeSet::new();
        for raw in &self.set {
            let Some((name, value)) = raw.split_once('=') else {
                return Err(CliError::InvalidArgument {
                    message: format!("--set {raw:?}: expected FIELD=VALUE"),
                });
            };
            let name = name.trim();
            if !seen.insert(name.to_string()) {
                return Err(CliError::InvalidArgument {
                    message: format!("--set {name} given more than once"),
                });
            }
            let Some(field) = spec.field(name) else {
                let message = match name {
                    "title" => "set the title with --title".to_string(),
                    "uid" => "the uid is minted by `atomic vault new`".to_string(),
                    _ => format!(
                        "not a field of {} (declared: {})",
                        self.kind,
                        declared_fields(spec)
                    ),
                };
                rejections.push(Rejection {
                    code: KindViolationCode::UndeclaredField.as_str(),
                    field: Some(name.to_string()),
                    message,
                });
                continue;
            };
            match parse_set_value(field, value) {
                Ok(v) => {
                    fm.insert(name.to_string(), v);
                }
                Err(e) => rejections.push(Rejection {
                    code: match field.field_type.base {
                        BaseType::Enum => KindViolationCode::NotInEnum,
                        _ => KindViolationCode::WrongType,
                    }
                    .as_str(),
                    field: Some(name.to_string()),
                    message: e.to_string(),
                }),
            }
        }
        if !rejections.is_empty() {
            return Err(self.reject(&rejections));
        }

        apply_defaults(spec, &mut fm);
        if let Err(violations) = repo.canonicalize_kind_refs(spec, &mut fm) {
            let rejections: Vec<Rejection> = violations.into_iter().map(Into::into).collect();
            return Err(self.reject(&rejections));
        }
        let uid = mint_kind_uid();
        fm.insert("uid".into(), Value::String(uid.clone()));
        if let Some(title) = &self.title {
            fm.insert("title".into(), Value::String(title.clone()));
        }
        let document = render_frontmatter_document(&fm, &body);

        // Validate the exact bytes that would be written (fail closed).
        let files = repo
            .kind_files(&KindSource::WorkingCopy)
            .map_err(CliError::Repository)?;
        let resolver = KindRefResolver::new(&files);
        match check_instance(spec, &uid, document.as_bytes(), &resolver) {
            InstanceCheck::Checked { report, .. } if report.conforms => {}
            InstanceCheck::Checked { report, .. } => {
                let rejections: Vec<Rejection> =
                    report.violations.into_iter().map(Into::into).collect();
                return Err(self.reject(&rejections));
            }
            InstanceCheck::Problem { code, message } => {
                return Err(self.reject(&[Rejection {
                    code: code.as_str(),
                    field: None,
                    message,
                }]));
            }
        }

        ensure_vault_exists(&repo)?;
        let rel = kind_instance_path(&self.kind, &uid);
        let path = repo.vault_dir().join(&rel);
        write_new_file(&path, &document)?;
        *self.progress.written.borrow_mut() = Some(display_path(&rel));
        // The graph is projected from the stored definition, so store the one
        // this instance was checked against first. Otherwise an edit not synced
        // yet gives the new node a false finding and no edges.
        let def_path = kind_definition_path(&self.kind);
        let definition = files
            .read(&def_path)
            .map_err(CliError::Repository)?
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|text| (def_path, text));
        ingest(
            &repo,
            definition
                .into_iter()
                .chain([(rel.clone(), document)])
                .collect(),
        )?;

        warn_if_definition_unrecorded(&repo, &self.kind)?;

        let kg_id = repo
            .kind_instance_iri(&self.kind, &uid)
            .map_err(CliError::Repository)?;
        if self.json {
            let out = serde_json::json!({
                "written": true,
                "uid": uid,
                "kind": self.kind,
                "kg_id": kg_id,
                "file": display_path(&rel),
            });
            println!("{out}");
        } else {
            println!(
                "{} {}  ({}:{uid})",
                success("Created"),
                display_path(&rel),
                self.kind
            );
            // `<kind>:<uid>` names the instance in refs; `atomic query` takes this.
            if let Some(kg_id) = kg_id {
                println!("  KG id: {kg_id}");
            }
            // The instance is written and ingested but not recorded, so the
            // view does not see it until the operator records it. See ADR 0001
            // decision 4.
            for line in record_hint(&rel, &format!("docs: add {} instance", self.kind)) {
                println!("  {line}");
            }
        }
        Ok(())
    }
}

/// The definition must be recorded in the current view before instances
/// are, or the instances' changes will not depend on it (and an `insert`
/// of an instance into another view would not bring its schema along).
fn warn_if_definition_unrecorded(
    repo: &atomic_repository::Repository,
    kind: &str,
) -> CliResult<()> {
    let def = display_path(&kind_definition_path(kind));
    let view = repo.current_view();
    let recorded = repo
        .visible_file_paths(view)
        .map_err(CliError::Repository)?
        .contains(&def);
    if !recorded {
        eprintln!(
            "{} {def} is not recorded in view '{view}' yet, so changes to this instance won't \
             depend on it. Record the definition first:",
            warning("⚠")
        );
        for line in record_hint(
            &kind_definition_path(kind),
            &format!("feat: add {kind} kind"),
        ) {
            eprintln!("  {line}");
        }
    }
    Ok(())
}

fn declared_fields(spec: &atomic_canonical::kind_spec::KindSpec) -> String {
    if spec.fields.is_empty() {
        "none".to_string()
    } else {
        spec.fields.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}
