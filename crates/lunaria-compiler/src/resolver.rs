//! Single-module source/file loader for Lunaria.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use lunaria_syntax::{AstArena, AstId, Interner, parse};

use crate::diagnostic::CompilerDiagnostics;
use crate::types::ModuleId;

/// A single parsed `.luna` module in the resolved [`ModuleGraph`].
#[derive(Debug)]
pub struct LoadedModule {
    pub id: ModuleId,
    pub name: String,
    pub path: String,
    pub source: String,
    pub root: AstId,
    pub arena: AstArena,
    pub interner: Interner,
    pub is_builtin: bool,
    pub imports: HashMap<String, ModuleId>,
}

/// Resolved module graph (single module).
#[derive(Debug)]
pub struct ModuleGraph {
    pub modules: Vec<LoadedModule>,
    pub entry: ModuleId,
    pub topo_order: Vec<ModuleId>,
}

impl ModuleGraph {
    pub fn get(&self, id: ModuleId) -> &LoadedModule {
        &self.modules[id.0]
    }
}

/// Loads `.luna` sources from memory or disk.
pub struct ModuleResolver {
    modules: Vec<LoadedModule>,
    topo_order: Vec<ModuleId>,
}

impl ModuleResolver {
    pub fn new(_search_dirs: Vec<PathBuf>) -> Self {
        Self {
            modules: Vec::new(),
            topo_order: Vec::new(),
        }
    }

    pub fn resolve_source(
        name: &str,
        source: &str,
        diags: &mut CompilerDiagnostics,
    ) -> ModuleGraph {
        let mut resolver = Self::new(Vec::new());
        let entry = resolver.load_in_memory(name, "<memory>", source, diags);
        ModuleGraph {
            modules: resolver.modules,
            entry,
            topo_order: resolver.topo_order,
        }
    }

    pub fn resolve_file(
        entry_path: &Path,
        diags: &mut CompilerDiagnostics,
    ) -> Result<ModuleGraph, String> {
        let canonical = entry_path.canonicalize().unwrap_or_else(|_| entry_path.to_path_buf());
        let mut resolver = Self::new(Vec::new());
        let name = canonical.file_stem().and_then(|s| s.to_str()).unwrap_or("main").to_string();
        let source = fs::read_to_string(&canonical)
            .map_err(|e| format!("failed to read `{}`: {e}", canonical.display()))?;
        let path_str = canonical.to_string_lossy().to_string();
        let entry = resolver.load_in_memory(&name, &path_str, &source, diags);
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
        diags: &mut CompilerDiagnostics,
    ) -> ModuleId {
        let id = ModuleId(self.modules.len());
        let parsed = parse(source);
        diags.extend_syntax(path_key, &parsed.diagnostics.items);

        self.modules.push(LoadedModule {
            id,
            name: name.to_string(),
            path: path_key.to_string(),
            source: source.to_string(),
            root: parsed.root,
            arena: parsed.arena,
            interner: parsed.interner,
            is_builtin: false,
            imports: HashMap::new(),
        });
        self.topo_order.push(id);
        id
    }
}
