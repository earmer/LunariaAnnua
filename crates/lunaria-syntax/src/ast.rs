use serde::{Deserialize, Serialize};

use crate::span::{Span, Symbol};
use crate::token::{AssignOp, BinOp, UnaryOp};

/// 32-bit index into `AstArena::nodes`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AstId(pub u32);

impl AstId {
    /// Returns the `usize` index into the arena.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Compact range of child `AstId`s stored in `AstArena::extra`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct AstRange {
    pub start: u32,
    pub len: u32,
}

impl AstRange {
    /// Empty child range.
    pub const EMPTY: Self = Self {
        start: 0,
        len: 0,
    };

    /// Returns `true` if the range has no elements.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Format alignment specifier in `f"{expr:...}"`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum FormatAlign {
    Left,
    Right,
    Center,
}

/// Format presentation kind in `f"{expr:...}"`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum FormatKind {
    HexLower,
    HexUpper,
    Binary,
    Octal,
}

/// Parsed compile-time format specifier for an `f"..."` interpolation segment.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct FormatSpec {
    pub fill: Option<char>,
    pub align: Option<FormatAlign>,
    pub alternate: bool,
    pub zero_pad: bool,
    pub width: Option<u16>,
    pub precision: Option<u16>,
    pub kind: Option<FormatKind>,
}

/// Compile-time capability annotation (`@no_alloc`, `@readonly_append`, `@transactional`, `@sandbox`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum CapabilityKind {
    NoAlloc,
    ReadonlyAppend,
    Transactional,
    Sandbox,
    Host,
    Custom(Symbol),
}

/// Flat AST arena storing all nodes contiguously for cache locality and O(1) teardown.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AstArena {
    pub nodes: Vec<AstNode>,
    pub spans: Vec<Span>,
    pub extra: Vec<AstId>,
}

impl AstArena {
    /// Creates a new empty AST arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new AST arena with pre-allocated capacity.
    pub fn with_capacity(nodes: usize, extra: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(nodes),
            spans: Vec::with_capacity(nodes),
            extra: Vec::with_capacity(extra),
        }
    }

    /// Allocates a node with its source span and returns its `AstId`.
    #[inline]
    pub fn alloc(&mut self, node: AstNode, span: Span) -> AstId {
        let id = AstId(self.nodes.len() as u32);
        self.nodes.push(node);
        self.spans.push(span);
        id
    }

    /// Stores a slice of child `AstId`s in `extra` and returns a compact `AstRange`.
    #[inline]
    pub fn alloc_list(&mut self, items: &[AstId]) -> AstRange {
        if items.is_empty() {
            return AstRange::EMPTY;
        }
        let start = self.extra.len() as u32;
        self.extra.extend_from_slice(items);
        AstRange {
            start,
            len: items.len() as u32,
        }
    }

    /// Returns a reference to the node at `id`.
    #[inline]
    pub fn get(&self, id: AstId) -> &AstNode {
        &self.nodes[id.index()]
    }

    /// Returns the source span of the node at `id`.
    #[inline]
    pub fn span(&self, id: AstId) -> Span {
        self.spans[id.index()]
    }

    /// Returns the slice of child `AstId`s for `range`.
    #[inline]
    pub fn slice(&self, range: AstRange) -> &[AstId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.extra[start..end]
    }

    /// Returns the total number of allocated AST nodes.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no nodes have been allocated.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Root binding name of an assignment target (`x`, `x.f`, `x[i].f`, ...).
    ///
    /// Shared by the checker's `const` reassignment rule and the lowerer's loop-carried
    /// variable collection so the two cannot disagree on chains.
    pub fn root_ident(&self, id: AstId) -> Option<Symbol> {
        let mut cur = id;
        loop {
            match *self.get(cur) {
                AstNode::Ident(sym) => return Some(sym),
                AstNode::FieldAccess {
                    object,
                    ..
                }
                | AstNode::Index {
                    object,
                    ..
                } => cur = object,
                _ => return None,
            }
        }
    }
}

/// Flat AST node representation for the full `.luna` language.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AstNode {
    // Top-level
    Module {
        items: AstRange,
    },
    Import {
        /// Dotted module path segments (each is an `Ident`), or empty when `path_str` is set.
        path: AstRange,
        /// Optional string path (`import "foo/bar.luna"`).
        path_str: Option<Symbol>,
        /// Optional alias (`as alias`).
        alias: Option<Symbol>,
    },
    Capability {
        kind: CapabilityKind,
    },
    FnDecl {
        is_pub: bool,
        is_inline: bool,
        receiver: Option<AstId>,
        name: Symbol,
        caps: AstRange,
        params: AstRange,
        ret_type: Option<AstId>,
        body: AstId,
    },
    Param {
        name: Symbol,
        ty: Option<AstId>,
        default: Option<AstId>,
    },
    StructDecl {
        is_pub: bool,
        is_ref: bool,
        name: Symbol,
        caps: AstRange,
        fields: AstRange,
    },
    FieldDecl {
        is_pub: bool,
        name: Symbol,
        ty: AstId,
        default: Option<AstId>,
    },
    EnumDecl {
        is_pub: bool,
        name: Symbol,
        variants: AstRange,
    },
    EnumVariant {
        name: Symbol,
        payload: AstRange,
    },
    InterfaceDecl {
        is_pub: bool,
        name: Symbol,
        methods: AstRange,
    },
    InterfaceMethod {
        name: Symbol,
        params: AstRange,
        ret_type: Option<AstId>,
    },
    ConstDecl {
        is_pub: bool,
        name: Symbol,
        ty: Option<AstId>,
        init: Option<AstId>,
    },

    // Types
    TypeNamed {
        path: AstRange,
    },
    TypeSlice {
        elem: AstId,
    },
    TypeDynArray {
        elem: AstId,
    },
    TypeMap {
        key: AstId,
        value: AstId,
    },
    TypeOptional {
        inner: AstId,
    },
    TypeResult {
        inner: AstId,
    },
    TypeWeak {
        inner: AstId,
    },
    TypeFn {
        params: AstRange,
        ret: Option<AstId>,
    },

    // Statements
    Block {
        stmts: AstRange,
    },
    VarDecl {
        is_mut: bool,
        is_const: bool,
        name: Symbol,
        ty: Option<AstId>,
        init: Option<AstId>,
    },
    Assign {
        target: AstId,
        op: AssignOp,
        value: AstId,
    },
    Return {
        value: Option<AstId>,
    },
    Break {
        value: Option<AstId>,
    },
    Continue,
    ExprStmt {
        expr: AstId,
    },
    While {
        cond: AstId,
        body: AstId,
    },
    For {
        index: Option<Symbol>,
        binding: Symbol,
        iter: AstId,
        body: AstId,
    },

    // Expressions
    IntLit(i64),
    FloatLit(f64),
    StrLit(Symbol),
    FormatStr {
        parts: AstRange,
    },
    FormatPart {
        expr: AstId,
        spec: FormatSpec,
    },
    BoolLit(bool),
    NilLit,
    Ident(Symbol),
    EnumShorthand {
        name: Symbol,
    },
    Unary {
        op: UnaryOp,
        operand: AstId,
    },
    Binary {
        op: BinOp,
        lhs: AstId,
        rhs: AstId,
    },
    Call {
        callee: AstId,
        args: AstRange,
        trailing_block: Option<AstId>,
    },
    CallArg {
        name: Option<Symbol>,
        value: AstId,
    },
    FieldAccess {
        object: AstId,
        field: Symbol,
    },
    Index {
        object: AstId,
        index: AstId,
    },
    StructLit {
        ty: Option<AstId>,
        fields: AstRange,
    },
    StructLitField {
        name: Symbol,
        value: AstId,
    },
    MapLit {
        entries: AstRange,
    },
    MapEntry {
        key: AstId,
        value: AstId,
    },
    ArrayLit {
        elems: AstRange,
    },
    If {
        cond: AstId,
        capture: Option<Symbol>,
        then_branch: AstId,
        else_branch: Option<AstId>,
    },
    Match {
        scrutinee: AstId,
        arms: AstRange,
    },
    MatchArm {
        pattern: AstId,
        guard: Option<AstId>,
        body: AstId,
    },
    Closure {
        params: AstRange,
        ret_type: Option<AstId>,
        body: AstId,
    },
    Try {
        expr: AstId,
    },
    Catch {
        expr: AstId,
        binding: Option<Symbol>,
        handler: AstId,
    },
    TrailingBlock {
        expr: AstId,
        block: AstId,
    },
    Cast {
        expr: AstId,
        ty: AstId,
    },
    FullRange,
    Error,
}

impl AstNode {
    /// Visits every direct child node in declaration order.
    ///
    /// This is the structural walk shared by the resolver, checker, and lowerer.
    /// `Closure` and declaration nodes do contribute their syntactic children; callers
    /// that reason about scopes (for example loop-carried phi collection) must stop at
    /// those boundaries themselves.
    pub fn for_each_child(&self, arena: &AstArena, f: &mut dyn FnMut(AstId)) {
        fn range(arena: &AstArena, ids: AstRange, f: &mut dyn FnMut(AstId)) {
            for &id in arena.slice(ids) {
                f(id);
            }
        }
        fn opt(id: Option<AstId>, f: &mut dyn FnMut(AstId)) {
            if let Some(id) = id {
                f(id);
            }
        }
        match self {
            // Leaves: literals, names, capabilities, markers.
            Self::Capability {
                ..
            }
            | Self::Continue
            | Self::IntLit(_)
            | Self::FloatLit(_)
            | Self::StrLit(_)
            | Self::BoolLit(_)
            | Self::NilLit
            | Self::Ident(_)
            | Self::EnumShorthand {
                ..
            }
            | Self::FullRange
            | Self::Error => {}
            // One child list.
            Self::Module {
                items,
            }
            | Self::Import {
                path: items,
                ..
            }
            | Self::Block {
                stmts: items,
            }
            | Self::EnumDecl {
                variants: items,
                ..
            }
            | Self::EnumVariant {
                payload: items,
                ..
            }
            | Self::InterfaceDecl {
                methods: items,
                ..
            }
            | Self::TypeNamed {
                path: items,
            }
            | Self::FormatStr {
                parts: items,
            }
            | Self::MapLit {
                entries: items,
            }
            | Self::ArrayLit {
                elems: items,
            } => range(arena, *items, f),
            // One child expression.
            Self::TypeSlice {
                elem: child,
            }
            | Self::TypeDynArray {
                elem: child,
            }
            | Self::TypeOptional {
                inner: child,
            }
            | Self::TypeResult {
                inner: child,
            }
            | Self::TypeWeak {
                inner: child,
            }
            | Self::ExprStmt {
                expr: child,
            }
            | Self::Try {
                expr: child,
            }
            | Self::FormatPart {
                expr: child,
                ..
            }
            | Self::Unary {
                operand: child,
                ..
            }
            | Self::FieldAccess {
                object: child,
                ..
            }
            | Self::CallArg {
                value: child,
                ..
            }
            | Self::StructLitField {
                value: child,
                ..
            } => f(*child),
            // Two child expressions, left to right.
            Self::Binary {
                lhs,
                rhs,
                ..
            }
            | Self::Index {
                object: lhs,
                index: rhs,
            }
            | Self::MapEntry {
                key: lhs,
                value: rhs,
            }
            | Self::Assign {
                target: lhs,
                value: rhs,
                ..
            }
            | Self::While {
                cond: lhs,
                body: rhs,
            }
            | Self::For {
                iter: lhs,
                body: rhs,
                ..
            }
            | Self::Cast {
                expr: lhs,
                ty: rhs,
            }
            | Self::Catch {
                expr: lhs,
                handler: rhs,
                ..
            }
            | Self::TrailingBlock {
                expr: lhs,
                block: rhs,
            }
            | Self::TypeMap {
                key: lhs,
                value: rhs,
            } => {
                f(*lhs);
                f(*rhs);
            }
            // One optional child.
            Self::Return {
                value,
            }
            | Self::Break {
                value,
            } => opt(*value, f),
            // Optional type plus optional initializer/default.
            Self::VarDecl {
                ty,
                init,
                ..
            }
            | Self::ConstDecl {
                ty,
                init,
                ..
            }
            | Self::Param {
                ty,
                default: init,
                ..
            } => {
                opt(*ty, f);
                opt(*init, f);
            }
            Self::FieldDecl {
                ty,
                default,
                ..
            } => {
                f(*ty);
                opt(*default, f);
            }
            // Optional child list plus optional type.
            Self::TypeFn {
                params,
                ret,
            }
            | Self::InterfaceMethod {
                params,
                ret_type: ret,
                ..
            } => {
                range(arena, *params, f);
                opt(*ret, f);
            }
            Self::StructDecl {
                caps,
                fields,
                ..
            } => {
                range(arena, *caps, f);
                range(arena, *fields, f);
            }
            Self::FnDecl {
                receiver,
                caps,
                params,
                ret_type,
                body,
                ..
            } => {
                opt(*receiver, f);
                range(arena, *caps, f);
                range(arena, *params, f);
                opt(*ret_type, f);
                f(*body);
            }
            Self::Call {
                callee,
                args,
                trailing_block,
            } => {
                f(*callee);
                range(arena, *args, f);
                opt(*trailing_block, f);
            }
            Self::StructLit {
                ty,
                fields,
            } => {
                opt(*ty, f);
                range(arena, *fields, f);
            }
            Self::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                f(*cond);
                f(*then_branch);
                opt(*else_branch, f);
            }
            Self::Match {
                scrutinee,
                arms,
            } => {
                f(*scrutinee);
                range(arena, *arms, f);
            }
            Self::MatchArm {
                pattern,
                guard,
                body,
            } => {
                f(*pattern);
                opt(*guard, f);
                f(*body);
            }
            Self::Closure {
                params,
                ret_type,
                body,
            } => {
                range(arena, *params, f);
                opt(*ret_type, f);
                f(*body);
            }
        }
    }
}
