//! Standard library `OP_CALL_HOST` bindings (`std.math` and `std.io`).

use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use lunaria_vm::HostRegistry;

use crate::vfs::VfsBackend;

/// Registers `std.math.*` and `std.io.*` (writing to stdout) into `reg`.
pub fn register_stdlib(reg: &mut HostRegistry) {
    register_math(reg);
    register_io(reg, None);
}

/// Registers `std.math.*` and `std.io.*` writing to a custom shared `writer` (for testing).
pub fn register_stdlib_with_writer(reg: &mut HostRegistry, writer: Arc<Mutex<dyn Write + Send>>) {
    register_math(reg);
    register_io(reg, Some(writer));
}

/// Registers `std.fs.*` host functions backed by the injected [`VfsBackend`].
pub fn register_fs(reg: &mut HostRegistry, vfs: Arc<dyn VfsBackend>) {
    let vfs_read = vfs.clone();
    reg.register("std.fs.read_text", move |call| {
        let path = call.arg_str(0)?;
        let text = match vfs_read.read(&path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        };
        call.ret_str(&text)
    });

    let vfs_write = vfs.clone();
    reg.register("std.fs.write_text", move |call| {
        let path = call.arg_str(0)?;
        let data = call.arg_str(2)?;
        let ok = vfs_write.write(&path, data.as_bytes()).is_ok();
        call.ret_bool(ok)
    });

    let vfs_exists = vfs;
    reg.register("std.fs.exists", move |call| {
        let path = call.arg_str(0)?;
        call.ret_bool(vfs_exists.exists(&path))
    });
}

fn register_math(reg: &mut HostRegistry) {
    macro_rules! unary_f64 {
        ($name:literal, $op:expr) => {
            reg.register($name, |call| {
                let x = call.arg_f64(0)?;
                call.ret_f64($op(x))
            });
        };
    }
    macro_rules! binary_f64 {
        ($name:literal, $op:expr) => {
            reg.register($name, |call| {
                let a = call.arg_f64(0)?;
                let b = call.arg_f64(1)?;
                call.ret_f64($op(a, b))
            });
        };
    }

    unary_f64!("std.math.sqrt", f64::sqrt);
    unary_f64!("std.math.sin", f64::sin);
    unary_f64!("std.math.cos", f64::cos);
    unary_f64!("std.math.tan", f64::tan);
    unary_f64!("std.math.abs", f64::abs);
    unary_f64!("std.math.floor", f64::floor);
    unary_f64!("std.math.ceil", f64::ceil);
    binary_f64!("std.math.pow", f64::powf);
    binary_f64!("std.math.min", f64::min);
    binary_f64!("std.math.max", f64::max);

    reg.register("std.math.__clamp_f64", |call| {
        let x = call.arg_f64(0)?;
        let lo = call.arg_f64(1)?;
        let hi = call.arg_f64(2)?;
        let out = if x.is_nan() || lo.is_nan() || hi.is_nan() {
            f64::NAN
        } else if x < lo {
            lo
        } else if x > hi {
            hi
        } else {
            x
        };
        call.ret_f64(out)
    });

    reg.register("std.math.__abs_i64", |call| {
        let x = call.arg_i64(0)?;
        call.ret_i64(x.wrapping_abs())
    });
    reg.register("std.math.__min_i64", |call| {
        let a = call.arg_i64(0)?;
        let b = call.arg_i64(1)?;
        call.ret_i64(a.min(b))
    });
    reg.register("std.math.__max_i64", |call| {
        let a = call.arg_i64(0)?;
        let b = call.arg_i64(1)?;
        call.ret_i64(a.max(b))
    });
    reg.register("std.math.__clamp_i64", |call| {
        let x = call.arg_i64(0)?;
        let lo = call.arg_i64(1)?;
        let hi = call.arg_i64(2)?;
        call.ret_i64(x.max(lo).min(hi))
    });
}

fn write_out(writer: &Option<Arc<Mutex<dyn Write + Send>>>, s: &str) {
    if let Some(w) = writer {
        if let Ok(mut guard) = w.lock() {
            let _ = guard.write_all(s.as_bytes());
        }
    } else {
        print!("{s}");
    }
}

fn register_io(reg: &mut HostRegistry, writer: Option<Arc<Mutex<dyn Write + Send>>>) {
    macro_rules! reg_io {
        ($name:literal, $body:expr) => {{
            let w = writer.clone();
            reg.register($name, move |call| {
                let f: fn(&mut lunaria_vm::HostCall<'_>) -> Result<String, u32> = $body;
                let s = f(call)?;
                write_out(&w, &s);
                Ok(())
            });
        }};
    }

    reg_io!("std.io.__print_i64", |c| Ok(c.arg_i64(0)?.to_string()));
    reg_io!("std.io.__println_i64", |c| Ok(format!("{}\n", c.arg_i64(0)?)));
    reg_io!("std.io.__print_u64", |c| Ok(c.arg_u64(0)?.to_string()));
    reg_io!("std.io.__println_u64", |c| Ok(format!("{}\n", c.arg_u64(0)?)));
    reg_io!("std.io.__print_f64", |c| Ok(c.arg_f64(0)?.to_string()));
    reg_io!("std.io.__println_f64", |c| Ok(format!("{}\n", c.arg_f64(0)?)));
    reg_io!("std.io.__print_bool", |c| Ok(if c.arg_bool(0)? {
        "true"
    } else {
        "false"
    }
    .to_owned()));
    reg_io!("std.io.__println_bool", |c| {
        Ok(if c.arg_bool(0)? {
            "true\n"
        } else {
            "false\n"
        }
        .to_owned())
    });
    reg_io!("std.io.__print_str", |c| c.arg_str(0));
    reg_io!("std.io.__println_str", |c| Ok(format!("{}\n", c.arg_str(0)?)));
    reg_io!("std.io.__println_empty", |_| Ok("\n".to_owned()));
}
