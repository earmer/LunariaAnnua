//! `std.gfx` — `RenderCommandBuffer`, trait-abstracted `VfsBackend` & async `RID`
//! `ResourceLoader`, and `xxHash64`-keyed SkSL `ShaderCache` with `UniformPacking`.

use crate::math::{Mat4, Rect, Vec4};
use bytemuck::NoUninit;
use lunaria_ffi::{StructLayoutSchema, UniformPacking};
use lunaria_handles::{HandleKey, SlotMap};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;
use xxhash_rust::xxh64::xxh64;

/// A single recorded graphics command inside [`RenderCommandBuffer`].
#[derive(Clone, Debug, PartialEq)]
pub enum RenderCommand {
    Clear {
        color: Vec4,
    },
    DrawRect {
        rect: Rect,
        color: Vec4,
        radius: f32,
    },
    DrawImage {
        rid: HandleKey,
        rect: Rect,
    },
    DrawShader {
        shader_id: HandleKey,
        rect: Rect,
        uniforms: Vec<u8>,
    },
    PushClip {
        rect: Rect,
    },
    PopClip,
    PushTransform {
        matrix: Mat4,
    },
    PopTransform,
}

/// Per-frame command buffer batching draw, shader, clip, and image operations into a single flush.
#[derive(Clone, Debug, Default)]
pub struct RenderCommandBuffer {
    commands: Vec<RenderCommand>,
}

macro_rules! push_cmds {
    ($($fn:ident($($arg:ident : $ty:ty),*) => $variant:ident $({ $($field:ident),* })?),* $(,)?) => {
        $(
            pub fn $fn(&mut self, $($arg: $ty),*) {
                self.commands.push(RenderCommand::$variant $({ $($field),* })?);
            }
        )*
    };
}

impl RenderCommandBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            commands: Vec::with_capacity(capacity),
        }
    }

    impl_accessors! {
        pub fn len(&self) -> usize { self.commands.len() }
        pub fn is_empty(&self) -> bool { self.commands.is_empty() }
        pub fn commands(&self) -> &[RenderCommand] { &self.commands }
    }

    push_cmds! {
        clear_screen(color: Vec4) => Clear { color },
        draw_rect(rect: Rect, color: Vec4, radius: f32) => DrawRect { rect, color, radius },
        draw_image(rid: HandleKey, rect: Rect) => DrawImage { rid, rect },
        draw_shader(shader_id: HandleKey, rect: Rect, uniforms: Vec<u8>) => DrawShader { shader_id, rect, uniforms },
        push_clip(rect: Rect) => PushClip { rect },
        pop_clip() => PopClip,
        push_transform(matrix: Mat4) => PushTransform { matrix },
        pop_transform() => PopTransform,
    }

    pub fn draw_shader_pod<T: NoUninit>(&mut self, shader_id: HandleKey, rect: Rect, uniforms: &T) {
        self.draw_shader(shader_id, rect, bytemuck::bytes_of(uniforms).to_vec());
    }

    /// Delivers all recorded commands to `sink` and clears the buffer for the next frame.
    pub fn flush(&mut self, mut sink: impl FnMut(&[RenderCommand])) {
        if !self.commands.is_empty() {
            sink(&self.commands);
            self.commands.clear();
        }
    }
}

/// Errors returned by [`VfsBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VfsError {
    NotFound(String),
    Io(String),
}

impl_display_error!(VfsError, self =>
    Self::NotFound(path) => |f: &mut std::fmt::Formatter<'_>| write!(f, "vfs path not found: {path}"),
    Self::Io(msg) => |f: &mut std::fmt::Formatter<'_>| write!(f, "vfs io error: {msg}"),
);

/// Trait-abstracted virtual filesystem (`std.fs` / `std.vfs`) for host-injected file access.
pub trait VfsBackend: Send + Sync {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError>;
    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError>;
    fn exists(&self, path: &str) -> bool;
    fn list(&self, prefix: &str) -> Vec<String>;
}

/// In-memory [`VfsBackend`] implementation for tests and embedded assets.
#[derive(Debug, Default)]
pub struct MemoryVfs {
    files: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl Clone for MemoryVfs {
    fn clone(&self) -> Self {
        let map = self.files.read().map(|g| g.clone()).unwrap_or_default();
        Self {
            files: RwLock::new(map),
        }
    }
}

impl MemoryVfs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, path: impl Into<String>, data: impl Into<Vec<u8>>) {
        if let Ok(mut g) = self.files.write() {
            g.insert(path.into(), data.into());
        }
    }

    pub fn remove(&mut self, path: &str) -> Option<Vec<u8>> {
        self.files.write().ok().and_then(|mut g| g.remove(path))
    }
}

impl VfsBackend for MemoryVfs {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let g = self.files.read().map_err(|e| VfsError::Io(e.to_string()))?;
        g.get(path).cloned().ok_or_else(|| VfsError::NotFound(path.to_owned()))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError> {
        let mut g = self.files.write().map_err(|e| VfsError::Io(e.to_string()))?;
        g.insert(path.to_owned(), data.to_vec());
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        self.files.read().map(|g| g.contains_key(path)).unwrap_or(false)
    }

    fn list(&self, prefix: &str) -> Vec<String> {
        self.files
            .read()
            .map(|g| g.keys().filter(|k| k.starts_with(prefix)).cloned().collect())
            .unwrap_or_default()
    }
}

/// Local-filesystem [`VfsBackend`] rooted at `root`, normalizing paths so they cannot escape `root`.
#[derive(Clone, Debug)]
pub struct LocalFsVfs {
    root: PathBuf,
}

impl LocalFsVfs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, rel: &str) -> Result<PathBuf, VfsError> {
        let mut normalized = PathBuf::new();
        for comp in Path::new(rel).components() {
            match comp {
                Component::Normal(seg) => normalized.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() {
                        return Err(VfsError::Io(format!("path escapes VFS root: {rel}")));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(VfsError::Io(format!("absolute path not allowed in VFS: {rel}")));
                }
            }
        }
        Ok(self.root.join(normalized))
    }
}

impl VfsBackend for LocalFsVfs {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let full = self.resolve(path)?;
        std::fs::read(&full).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                VfsError::NotFound(path.to_owned())
            } else {
                VfsError::Io(e.to_string())
            }
        })
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError> {
        let full = self.resolve(path)?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| VfsError::Io(e.to_string()))?;
        }
        std::fs::write(&full, data).map_err(|e| VfsError::Io(e.to_string()))
    }

    fn exists(&self, path: &str) -> bool {
        self.resolve(path).is_ok_and(|p| p.exists())
    }

    fn list(&self, prefix: &str) -> Vec<String> {
        let Ok(dir) = self.resolve(prefix) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if let Ok(rel) = entry.path().strip_prefix(&self.root)
                && let Some(s) = rel.to_str()
            {
                out.push(s.to_owned());
            }
        }
        out.sort();
        out
    }
}

/// Loading lifecycle state of an async `RID` resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceState {
    Pending,
    Ready(Vec<u8>),
    Failed(String),
}

/// Entry stored inside [`ResourceLoader`]'s `SlotMap`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceEntry {
    pub path: String,
    pub state: ResourceState,
}

/// Non-blocking `RID` resource loader backed by a [`VfsBackend`] and [`SlotMap`].
///
/// Scripts immediately receive a [`HandleKey`] (`RID`) in [`ResourceState::Pending`] so the
/// renderer can draw a placeholder halo on the first frame while the host resolves pending loads.
pub struct ResourceLoader<V: VfsBackend> {
    vfs: V,
    slots: SlotMap<ResourceEntry>,
    pending: Vec<HandleKey>,
}

impl<V: VfsBackend> ResourceLoader<V> {
    pub fn new(vfs: V) -> Self {
        Self {
            vfs,
            slots: SlotMap::new(),
            pending: Vec::new(),
        }
    }

    impl_accessors! {
        pub fn vfs(&self) -> &V { &self.vfs }
    }
    impl_accessors! {
        pub fn vfs_mut(&mut self) -> &mut V { &mut self.vfs }
    }

    /// Requests a resource by VFS path, returning its `RID` immediately in `Pending` state.
    pub fn request(&mut self, path: impl Into<String>) -> HandleKey {
        let rid = self.slots.insert(ResourceEntry {
            path: path.into(),
            state: ResourceState::Pending,
        });
        self.pending.push(rid);
        rid
    }

    /// Resolves a single pending resource from the VFS backend.
    pub fn poll_one(&mut self, rid: HandleKey) -> Option<&ResourceState> {
        let path = self
            .slots
            .get(rid)
            .and_then(|e| matches!(e.state, ResourceState::Pending).then(|| e.path.clone()));
        if let Some(path) = path {
            let next = match self.vfs.read(&path) {
                Ok(bytes) => ResourceState::Ready(bytes),
                Err(err) => ResourceState::Failed(err.to_string()),
            };
            self.pending.retain(|&k| k != rid);
            self.slots.get_mut(rid)?.state = next;
        }
        self.state(rid)
    }

    /// Resolves all queued pending resources and returns the number processed.
    pub fn poll_all(&mut self) -> usize {
        core::mem::take(&mut self.pending)
            .into_iter()
            .filter(|&rid| self.poll_one(rid).is_some())
            .count()
    }

    pub fn state(&self, rid: HandleKey) -> Option<&ResourceState> {
        self.slots.get(rid).map(|e| &e.state)
    }

    /// Releases a resource slot, invalidating any existing `RID` handles via odd/even versioning.
    pub fn release(&mut self, rid: HandleKey) -> bool {
        self.pending.retain(|&k| k != rid);
        self.slots.remove(rid).is_some()
    }
}

/// Cached SkSL shader program paired with its [`UniformPacking`] layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledShader {
    pub hash: u64,
    pub source: String,
    pub packing: UniformPacking,
}

/// SkSL shader cache keyed by `xxHash64` source digest.
#[derive(Default)]
pub struct ShaderCache {
    by_hash: HashMap<u64, HandleKey>,
    shaders: SlotMap<CompiledShader>,
}

impl ShaderCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes the `xxHash64` digest of `source` and returns an existing or newly cached handle.
    pub fn compile_or_get(&mut self, source: &str, packing: UniformPacking) -> HandleKey {
        let hash = xxh64(source.as_bytes(), 0);
        if let Some(&rid) = self.by_hash.get(&hash).filter(|&&r| self.shaders.get(r).is_some()) {
            return rid;
        }
        let rid = self.shaders.insert(CompiledShader {
            hash,
            source: source.to_owned(),
            packing,
        });
        self.by_hash.insert(hash, rid);
        rid
    }

    pub fn get(&self, id: HandleKey) -> Option<&CompiledShader> {
        self.shaders.get(id)
    }

    /// Verifies that `schema` matches the shader's [`UniformPacking`] slot offsets byte-for-byte.
    pub fn validate_uniforms(&self, id: HandleKey, schema: &StructLayoutSchema) -> bool {
        self.shaders.get(id).is_some_and(|s| s.packing.verify_matches_schema(schema))
    }

    impl_accessors! {
        pub fn len(&self) -> usize { self.by_hash.len() }
        pub fn is_empty(&self) -> bool { self.by_hash.is_empty() }
    }
}
