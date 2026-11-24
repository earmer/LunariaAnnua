//! Multi-file module resolver for `.luna` source graphs and built-in `std.*` modules.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use lunaria_syntax::{AstArena, AstId, AstNode, Interner, Span, parse};

use crate::diagnostic::CompilerDiagnostics;
use crate::types::ModuleId;

/// A single parsed `.luna` module in the resolved [`ModuleGraph`].
#[derive(Debug)]
pub struct LoadedModule {
    pub id: ModuleId,
    /// Logical module name (e.g. `"main"`, `"math_utils"`, `"std.ui"`).
    pub name: String,
    /// Display file path (or `<memory>` / `<builtin:std.ui>`).
    pub path: String,
    /// Original UTF-8 source text.
    pub source: String,
    /// Root `AstNode::Module` id.
    pub root: AstId,
    pub arena: AstArena,
    pub interner: Interner,
    /// Whether this is a built-in `std.*` virtual module.
    pub is_builtin: bool,
    /// Mapping from imported local alias (e.g. `"ui"`, `"math_utils"`) to target `ModuleId`.
    pub imports: HashMap<String, ModuleId>,
}

/// Complete resolved graph of modules in topological dependency order.
#[derive(Debug)]
pub struct ModuleGraph {
    pub modules: Vec<LoadedModule>,
    pub entry: ModuleId,
    /// Topological order (dependencies before dependents).
    pub topo_order: Vec<ModuleId>,
}

impl ModuleGraph {
    /// Returns a reference to the module with `id`.
    pub fn get(&self, id: ModuleId) -> &LoadedModule {
        &self.modules[id.0]
    }
}

/// Resolves `.luna` imports from disk or in-memory sources.
pub struct ModuleResolver {
    search_dirs: Vec<PathBuf>,
    modules: Vec<LoadedModule>,
    path_to_id: HashMap<String, ModuleId>,
    visiting: Vec<String>,
    topo_order: Vec<ModuleId>,
}

impl ModuleResolver {
    /// Creates a new resolver with the given search directories.
    pub fn new(search_dirs: Vec<PathBuf>) -> Self {
        Self {
            search_dirs,
            modules: Vec::new(),
            path_to_id: HashMap::new(),
            visiting: Vec::new(),
            topo_order: Vec::new(),
        }
    }

    /// Resolves a single in-memory source module (plus any `std.*` imports).
    pub fn resolve_source(
        name: &str,
        source: &str,
        diags: &mut CompilerDiagnostics,
    ) -> ModuleGraph {
        let mut resolver = Self::new(Vec::new());
        let entry = resolver.load_in_memory(name, "<memory>", source, false, diags);
        ModuleGraph {
            modules: resolver.modules,
            entry,
            topo_order: resolver.topo_order,
        }
    }

    /// Resolves an entry `.luna` file on disk and all transitive `import` dependencies.
    pub fn resolve_file(
        entry_path: &Path,
        diags: &mut CompilerDiagnostics,
    ) -> Result<ModuleGraph, String> {
        let canonical = entry_path.canonicalize().unwrap_or_else(|_| entry_path.to_path_buf());
        let parent =
            canonical.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let mut resolver = Self::new(vec![parent]);
        let name = canonical.file_stem().and_then(|s| s.to_str()).unwrap_or("main").to_string();
        let source = fs::read_to_string(&canonical)
            .map_err(|e| format!("failed to read `{}`: {e}", canonical.display()))?;
        let path_str = canonical.to_string_lossy().to_string();
        let entry = resolver.load_in_memory(&name, &path_str, &source, false, diags);
        Ok(ModuleGraph {
            modules: resolver.modules,
            entry,
            topo_order: resolver.topo_order,
        })
    }

    fn load_in_memory(
        &mut self,
        name: &str,
        path_key: &str,
        source: &str,
        is_builtin: bool,
        diags: &mut CompilerDiagnostics,
    ) -> ModuleId {
        if let Some(&existing) = self.path_to_id.get(path_key) {
            return existing;
        }

        let id = ModuleId(self.modules.len());
        self.path_to_id.insert(path_key.to_string(), id);
        self.visiting.push(path_key.to_string());

        let parsed = parse(source);
        diags.extend_syntax(path_key, &parsed.diagnostics.items);

        // Extract import declarations before pushing the module so we can resolve them.
        struct RawImport {
            segs: Vec<String>,
            path_str: Option<String>,
            alias: Option<String>,
            span: Span,
        }
        let mut raw_imports: Vec<RawImport> = Vec::new();
        if let AstNode::Module {
            items,
        } = *parsed.arena.get(parsed.root)
        {
            for &item_id in parsed.arena.slice(items) {
                if let AstNode::Import {
                    path,
                    path_str,
                    alias,
                } = *parsed.arena.get(item_id)
                {
                    let segs: Vec<String> = parsed
                        .arena
                        .slice(path)
                        .iter()
                        .filter_map(|&seg_id| match *parsed.arena.get(seg_id) {
                            AstNode::Ident(sym) => Some(parsed.interner.resolve(sym).to_string()),
                            _ => None,
                        })
                        .collect();
                    let p_str = path_str.map(|s| parsed.interner.resolve(s).to_string());
                    let alias_str = alias.map(|s| parsed.interner.resolve(s).to_string());
                    raw_imports.push(RawImport {
                        segs,
                        path_str: p_str,
                        alias: alias_str,
                        span: parsed.arena.span(item_id),
                    });
                }
            }
        }

        self.modules.push(LoadedModule {
            id,
            name: name.to_string(),
            path: path_key.to_string(),
            source: source.to_string(),
            root: parsed.root,
            arena: parsed.arena,
            interner: parsed.interner,
            is_builtin,
            imports: HashMap::new(),
        });

        let mut resolved_imports = HashMap::new();
        for RawImport {
            segs,
            path_str,
            alias,
            span,
        } in raw_imports
        {
            let (target_name, default_alias) = if let Some(ref ps) = path_str {
                let stem =
                    Path::new(ps).file_stem().and_then(|s| s.to_str()).unwrap_or(ps).to_string();
                (ps.clone(), stem)
            } else {
                let joined = segs.join(".");
                let last = segs.last().cloned().unwrap_or_default();
                (joined, last)
            };
            let local_alias = alias.unwrap_or(default_alias);

            if let Some(target_id) =
                self.resolve_import(&segs, path_str.as_deref(), path_key, source, span, diags)
            {
                resolved_imports.insert(local_alias, target_id);
            } else if target_name.starts_with("std.") {
                // Unknown std module still gets a diagnostic from resolve_import.
            }
        }

        self.modules[id.0].imports = resolved_imports;
        self.visiting.pop();
        self.topo_order.push(id);
        id
    }

    fn resolve_import(
        &mut self,
        segs: &[String],
        path_str: Option<&str>,
        importer_path: &str,
        importer_source: &str,
        span: Span,
        diags: &mut CompilerDiagnostics,
    ) -> Option<ModuleId> {
        let dotted = segs.join(".");
        // 1. Check built-in `std.*` modules.
        if let Some(builtin_src) = builtin_module_source(&dotted) {
            let key = format!("<builtin:{dotted}>");
            return Some(self.load_in_memory(&dotted, &key, builtin_src, true, diags));
        }

        // 2. Locate file on disk relative to search_dirs.
        let rel_path = if let Some(ps) = path_str {
            PathBuf::from(ps)
        } else if !segs.is_empty() {
            let mut p = PathBuf::new();
            for (i, seg) in segs.iter().enumerate() {
                if i + 1 == segs.len() {
                    p.push(format!("{seg}.luna"));
                } else {
                    p.push(seg);
                }
            }
            p
        } else {
            return None;
        };

        let mut found: Option<PathBuf> = None;
        for dir in &self.search_dirs {
            let candidate = dir.join(&rel_path);
            if candidate.is_file() {
                found = Some(candidate.canonicalize().unwrap_or(candidate));
                break;
            }
        }

        let Some(target_path) = found else {
            diags.error(
                importer_path,
                importer_source.as_bytes(),
                "E2001",
                format!(
                    "unresolved import `{}`",
                    if dotted.is_empty() {
                        rel_path.display().to_string()
                    } else {
                        dotted
                    }
                ),
                span,
            );
            return None;
        };

        let target_key = target_path.to_string_lossy().to_string();
        if self.visiting.iter().any(|v| v == &target_key) {
            diags.error(
                importer_path,
                importer_source.as_bytes(),
                "E2002",
                format!("cyclic import detected involving `{target_key}`"),
                span,
            );
            return None;
        }

        if let Some(&existing) = self.path_to_id.get(&target_key) {
            return Some(existing);
        }

        let Ok(src) = fs::read_to_string(&target_path) else {
            diags.error(
                importer_path,
                importer_source.as_bytes(),
                "E2003",
                format!("failed to read imported module `{target_key}`"),
                span,
            );
            return None;
        };

        let mod_name =
            target_path.file_stem().and_then(|s| s.to_str()).unwrap_or("module").to_string();
        Some(self.load_in_memory(&mod_name, &target_key, &src, false, diags))
    }
}

/// Returns built-in stub declarations for standard library modules (`std.math`, `std.ui`, `std.fs`, `std.io`).
fn builtin_module_source(name: &str) -> Option<&'static str> {
    match name {
        "std.math" => Some(
            r#"
pub struct Vec2
    x: f32
    y: f32
end

pub fn abs_f32(x: f32) -> f32
    if x < 0.0 then
        return 0.0 - x
    end
    return x
end
"#,
        ),
        "std.ui" => Some(
            r#"
pub struct SlotNode
    id: i64
end

pub enum PortalMode
    CloudPopup
    Modal
    Overlay
end

pub enum ImageFit
    Cover
    Contain
    Fill
end

pub fn Portal(mode: PortalMode) -> SlotNode
    return SlotNode{ id = 1 }
end

pub fn Column(gap: i64) -> SlotNode
    return SlotNode{ id = 2 }
end

pub fn Row(gap: i64) -> SlotNode
    return SlotNode{ id = 3 }
end

pub fn Text(text: str) -> SlotNode
    return SlotNode{ id = 4 }
end

pub fn Badge(label: str) -> SlotNode
    return SlotNode{ id = 5 }
end

pub fn ProgressBar(value: f32) -> SlotNode
    return SlotNode{ id = 6 }
end

pub fn Image(texture: RID, fit: ImageFit) -> SlotNode
    return SlotNode{ id = 7 }
end

pub fn Spacer() -> SlotNode
    return SlotNode{ id = 8 }
end

pub fn FallbackError(message: str) -> SlotNode
    return SlotNode{ id = 9 }
end
"#,
        ),
        "std.fs" => Some(
            r#"
pub fn read_file(path: str) -> str
    return ""
end

pub fn write_file(path: str, data: str) -> bool
    return true
end
"#,
        ),
        "std.io" => Some(
            r#"
pub fn println(msg: str)
    return
end
"#,
        ),
        _ => None,
    }
}
