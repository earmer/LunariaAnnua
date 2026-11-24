//! Luau-style linear stack-based register allocator (`reg_top`, `max_stack_size`, `RegScope`).

/// Saved register stack watermark for lexical/expression scopes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegScope {
    saved_top: u8,
    saved_locals: usize,
}

/// Luau-style linear register allocator managing a 256-register VM frame window.
#[derive(Clone, Debug, Default)]
pub struct RegAllocator {
    /// Next free register slot (`0..=255`).
    reg_top: u8,
    /// High-water mark of registers used in this function (`FunctionMeta::max_stack_size`).
    max_stack_size: u8,
    /// Stack of active local variable bindings `(name, reg)`.
    locals: Vec<(String, u8)>,
}

impl RegAllocator {
    /// Creates a new empty register allocator.
    pub fn new() -> Self {
        Self {
            reg_top: 0,
            max_stack_size: 0,
            locals: Vec::new(),
        }
    }

    /// Returns the current register top (`reg_top`).
    pub const fn reg_top(&self) -> u8 {
        self.reg_top
    }

    /// Returns the peak register count (`max_stack_size`).
    pub const fn max_stack_size(&self) -> u8 {
        self.max_stack_size
    }

    /// Saves the current register & local watermark as a [`RegScope`].
    pub fn enter_scope(&self) -> RegScope {
        RegScope {
            saved_top: self.reg_top,
            saved_locals: self.locals.len(),
        }
    }

    /// Restores `reg_top` and frees all locals allocated since `scope` (`free_local_regs`).
    pub fn free_local_regs(&mut self, scope: RegScope) {
        self.locals.truncate(scope.saved_locals);
        self.reg_top = scope.saved_top;
    }

    /// Allocates a single temporary register and updates `max_stack_size`.
    pub fn alloc_temp(&mut self) -> Result<u8, String> {
        self.alloc_range(1)
    }

    /// Allocates `count` contiguous registers (e.g. for call argument windows or struct fields)
    /// and returns the base register index.
    pub fn alloc_range(&mut self, count: u8) -> Result<u8, String> {
        let base = self.reg_top;
        let next = base
            .checked_add(count)
            .ok_or_else(|| "register overflow: function exceeds 255 registers".to_string())?;
        self.reg_top = next;
        if next > self.max_stack_size {
            self.max_stack_size = next;
        }
        Ok(base)
    }

    /// Allocates a named local variable register (or `width` contiguous registers for structs).
    pub fn alloc_local(&mut self, name: impl Into<String>, width: u8) -> Result<u8, String> {
        let reg = self.alloc_range(width)?;
        self.bind_local(name.into(), reg);
        Ok(reg)
    }

    pub(crate) fn bind_local(&mut self, name: String, reg: u8) {
        self.locals.push((name, reg));
    }

    /// Looks up the base register of a named local variable (innermost binding wins).
    pub fn lookup_local(&self, name: &str) -> Option<u8> {
        self.locals.iter().rev().find(|(n, _)| n == name).map(|(_, r)| *r)
    }

    /// Resets `reg_top` back to a temporary watermark without popping locals.
    pub fn free_temps_to(&mut self, mark: u8) {
        debug_assert!(mark <= self.reg_top);
        self.reg_top = mark;
    }
}
