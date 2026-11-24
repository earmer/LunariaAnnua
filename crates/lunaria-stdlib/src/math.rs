//! `std.math` — 2D/3D/4D vectors, rectangles, 4x4 matrices, and damped spring physics.
//!
//! All types are `#[repr(C)]` POD (`bytemuck::Pod`) for zero-copy FFI and GPU uniform interop.

use bytemuck::{Pod, Zeroable};
use core::array;
use lunaria_ffi::LunariaLayoutRect;
use serde::{Deserialize, Serialize};
use std::ops::{Add, Div, Mul, Neg, Sub};

macro_rules! impl_vec_op {
    ($name:ident, $trait:ident, $method:ident, $op:tt, $($field:ident),+) => {
        impl $trait for $name {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self { Self::new($(self.$field $op rhs.$field),+) }
        }
    };
    ($name:ident, scalar $trait:ident, $method:ident, $op:tt, $($field:ident),+) => {
        impl $trait<f32> for $name {
            type Output = Self;
            fn $method(self, rhs: f32) -> Self { Self::new($(self.$field $op rhs),+) }
        }
    };
}

macro_rules! define_vec {
    ($doc:literal, $name:ident, $($field:ident),+) => {
        #[doc = $doc]
        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
        pub struct $name { $(pub $field: f32,)+ }

        impl $name {
            pub const ZERO: Self = Self { $($field: 0.0,)+ };
            pub const ONE: Self = Self { $($field: 1.0,)+ };
            pub const fn new($($field: f32),+) -> Self { Self { $($field,)+ } }
            pub fn dot(self, rhs: Self) -> f32 { 0.0 $(+ self.$field * rhs.$field)+ }
            pub fn length_sq(self) -> f32 { self.dot(self) }
            pub fn length(self) -> f32 { self.length_sq().sqrt() }
            pub fn normalize(self) -> Self {
                let len = self.length();
                if len > 0.0 { self / len } else { Self::ZERO }
            }
            pub fn lerp(self, rhs: Self, t: f32) -> Self { self + (rhs - self) * t }
        }

        impl_vec_op!($name, Add, add, +, $($field),+);
        impl_vec_op!($name, Sub, sub, -, $($field),+);
        impl_vec_op!($name, scalar Mul, mul, *, $($field),+);
        impl_vec_op!($name, scalar Div, div, /, $($field),+);
        impl Neg for $name {
            type Output = Self;
            fn neg(self) -> Self { Self::new($(-self.$field),+) }
        }
    };
}

define_vec!("2D single-precision vector.", Vec2, x, y);
define_vec!("3D single-precision vector.", Vec3, x, y, z);
define_vec!("4D single-precision vector (also used for RGBA colors).", Vec4, x, y, z, w);

impl Vec2 {
    pub fn distance(self, rhs: Self) -> f32 {
        (self - rhs).length()
    }
}

impl Vec3 {
    pub fn cross(self, rhs: Self) -> Self {
        Self::new(
            self.y * rhs.z - self.z * rhs.y,
            self.z * rhs.x - self.x * rhs.z,
            self.x * rhs.y - self.y * rhs.x,
        )
    }
}

/// Axis-aligned 2D rectangle.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0, 0.0);

    impl_methods! {
        pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self { Self { x, y, width, height } }
        pub fn from_min_max(min: Vec2, max: Vec2) -> Self { Self::new(min.x, min.y, (max.x - min.x).max(0.0), (max.y - min.y).max(0.0)) }
        pub const fn min(self) -> Vec2 { Vec2::new(self.x, self.y) }
        pub fn max(self) -> Vec2 { Vec2::new(self.x + self.width, self.y + self.height) }
        pub fn center(self) -> Vec2 { Vec2::new(self.x + self.width * 0.5, self.y + self.height * 0.5) }
        pub fn area(self) -> f32 { self.width.max(0.0) * self.height.max(0.0) }
        pub fn contains(self, p: Vec2) -> bool { p.x >= self.x && p.x <= self.x + self.width && p.y >= self.y && p.y <= self.y + self.height }
        pub fn intersects(self, other: Self) -> bool {
            self.x < other.x + other.width && self.x + self.width > other.x
                && self.y < other.y + other.height && self.y + self.height > other.y
        }
        pub fn union(self, other: Self) -> Self {
            let (a, b) = (self.max(), other.max());
            Self::from_min_max(Vec2::new(self.x.min(other.x), self.y.min(other.y)), Vec2::new(a.x.max(b.x), a.y.max(b.y)))
        }
        pub fn inset(self, amount: f32) -> Self {
            Self::new(self.x + amount, self.y + amount, (self.width - 2.0 * amount).max(0.0), (self.height - 2.0 * amount).max(0.0))
        }
    }
}

impl From<LunariaLayoutRect> for Rect {
    fn from(r: LunariaLayoutRect) -> Self {
        Self::new(r.x, r.y, r.width, r.height)
    }
}

/// Column-major 4x4 transformation matrix.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct Mat4 {
    pub cols: [[f32; 4]; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    pub const ZERO: Self = Self::from_cols([[0.0; 4]; 4]);
    pub const IDENTITY: Self = Self::diag(1.0, 1.0, 1.0, 1.0);

    pub const fn from_cols(cols: [[f32; 4]; 4]) -> Self {
        Self {
            cols,
        }
    }

    const fn diag(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self::from_cols([
            [x, 0.0, 0.0, 0.0],
            [0.0, y, 0.0, 0.0],
            [0.0, 0.0, z, 0.0],
            [0.0, 0.0, 0.0, w],
        ])
    }

    pub const fn translation(x: f32, y: f32, z: f32) -> Self {
        let mut cols = Self::IDENTITY.cols;
        cols[3] = [x, y, z, 1.0];
        Self::from_cols(cols)
    }

    pub const fn scale(sx: f32, sy: f32, sz: f32) -> Self {
        Self::diag(sx, sy, sz, 1.0)
    }

    pub fn rotation_z(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        let mut m = Self::IDENTITY;
        (m.cols[0][0], m.cols[0][1], m.cols[1][0], m.cols[1][1]) = (c, s, -s, c);
        m
    }

    pub fn orthographic(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        let (rml, tmb, fmn) = (right - left, top - bottom, far - near);
        let mut m = Self::diag(2.0 / rml, 2.0 / tmb, -2.0 / fmn, 1.0);
        m.cols[3] = [-(right + left) / rml, -(top + bottom) / tmb, -(far + near) / fmn, 1.0];
        m
    }

    impl_methods! {
        pub fn mul_mat4(self, rhs: Self) -> Self {
            Self::from_cols(array::from_fn(|c| array::from_fn(|r| (0..4).map(|k| self.cols[k][r] * rhs.cols[c][k]).sum())))
        }
        pub fn mul_vec4(self, v: Vec4) -> Vec4 {
            let m = self.cols;
            let r: [f32; 4] = array::from_fn(|i| m[0][i] * v.x + m[1][i] * v.y + m[2][i] * v.z + m[3][i] * v.w);
            Vec4::new(r[0], r[1], r[2], r[3])
        }
        pub fn transform_point2(self, p: Vec2) -> Vec2 {
            let out = self.mul_vec4(Vec4::new(p.x, p.y, 0.0, 1.0));
            Vec2::new(out.x, out.y)
        }
        pub fn transpose(self) -> Self {
            Self::from_cols(array::from_fn(|c| array::from_fn(|r| self.cols[r][c])))
        }
    }
}

impl Mul for Mat4 {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        self.mul_mat4(rhs)
    }
}

impl Mul<Vec4> for Mat4 {
    type Output = Vec4;
    fn mul(self, rhs: Vec4) -> Vec4 {
        self.mul_vec4(rhs)
    }
}

/// Second-order damped spring solver in 2D (`@no_alloc`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spring2D {
    pub position: Vec2,
    pub velocity: Vec2,
    pub target: Vec2,
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
    pub epsilon: f32,
}

impl Spring2D {
    impl_methods! {
        /// Creates a critically-ish damped spring at `initial` with default stiffness (180) and damping (24).
        pub fn new(initial: Vec2) -> Self { Self::with_params(initial, 180.0, 24.0, 1.0) }
        pub fn set_target(&mut self, target: Vec2) { self.target = target; }
        pub fn impulse(&mut self, dv: Vec2) { self.velocity = self.velocity + dv; }
        pub fn snap_to_target(&mut self) { self.position = self.target; self.velocity = Vec2::ZERO; }
        /// Returns `true` when both position error and velocity magnitude are below `epsilon`.
        pub fn is_settled(&self) -> bool {
            (self.position - self.target).length() <= self.epsilon && self.velocity.length() <= self.epsilon
        }
    }

    pub fn with_params(initial: Vec2, stiffness: f32, damping: f32, mass: f32) -> Self {
        Self {
            position: initial,
            velocity: Vec2::ZERO,
            target: initial,
            stiffness: stiffness.max(0.0),
            damping: damping.max(0.0),
            mass: mass.max(1e-4),
            epsilon: 1e-3,
        }
    }

    /// Advances the spring by `dt` seconds using semi-implicit Euler integration.
    ///
    /// Automatically sub-steps large `dt` values (> 1/120s) to maintain numerical stability.
    pub fn step(&mut self, dt: f32) -> Vec2 {
        if !dt.is_finite() || dt <= 0.0 {
            return self.position;
        }
        let steps = (dt * 120.0).ceil().max(1.0) as u32;
        let h = dt / (steps as f32);
        for _ in 0..steps {
            let accel = (-(self.position - self.target) * self.stiffness
                - self.velocity * self.damping)
                / self.mass;
            self.velocity = self.velocity + accel * h;
            self.position = self.position + self.velocity * h;
        }
        if self.is_settled() {
            self.snap_to_target();
        }
        self.position
    }
}
