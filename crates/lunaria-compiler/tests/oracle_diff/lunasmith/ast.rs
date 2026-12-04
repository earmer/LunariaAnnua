use std::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GenType {
    I64,
    U64,
    U8,
    I32,
    F64,
    Bool,
    Str,
    Pt,
    Item,
    Box,
    Kind,
    OptInt,
    OptStr,
    ArrayInt,
    ArrayItem,
    IntInt,
    IntStr,
    StrInt,
    StrItem,
    StrStr,
}

impl fmt::Display for GenType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use GenType::*;
        f.write_str(match self {
            I64 => "i64",
            U64 => "u64",
            U8 => "u8",
            I32 => "i32",
            F64 => "f64",
            Bool => "bool",
            Str => "str",
            Pt => "Pt",
            Item => "Item",
            Box => "Box",
            Kind => "Kind",
            OptInt => "?i64",
            OptStr => "?str",
            ArrayInt => "[..]i64",
            ArrayItem => "[..]Item",
            IntInt => "[i64]i64",
            IntStr => "[i64]str",
            StrInt => "[str]i64",
            StrItem => "[str]Item",
            StrStr => "[str]str",
        })
    }
}

pub(super) struct GenProgram(pub Vec<GenFn>);
pub(super) struct GenFn {
    pub name: &'static str,
    pub params: Vec<(&'static str, GenType)>,
    pub result: GenType,
    pub body: Vec<GenStmt>,
}

pub(super) enum GenStmt {
    Bind(String, GenType, bool, GenExpr),
    Assign(GenLValue, &'static str, GenExpr),
    If(GenExpr, Vec<Self>, Vec<Self>),
    Capture(GenExpr, String, Vec<Self>),
    For(Vec<String>, GenExpr, Vec<Self>),
    While(GenExpr, Vec<Self>),
    Match(GenExpr, Vec<(&'static str, Self)>),
    Effect(GenExpr),
    Return(GenExpr),
}

pub(super) enum GenLValue {
    Local(String),
    Field(GenExpr, &'static str),
    Index(GenExpr, GenExpr),
}

#[derive(Clone)]
pub(super) enum GenExpr {
    Atom(String),
    Binary(Box<Self>, &'static str, Box<Self>),
    Unary(&'static str, Box<Self>),
    Cast(Box<Self>, GenType),
    Field(Box<Self>, &'static str),
    Index(Box<Self>, Box<Self>),
    Call(Box<Self>, Vec<(Option<&'static str>, Self)>),
    Struct(GenType, Vec<(&'static str, Self)>),
    Array(Vec<Self>),
    Map(Vec<(Self, Self)>),
    Format(Box<Self>),
}

impl GenExpr {
    pub fn atom(value: impl ToString) -> Self {
        Self::Atom(value.to_string())
    }
    pub fn binary(self, op: &'static str, rhs: Self) -> Self {
        Self::Binary(Box::new(self), op, Box::new(rhs))
    }
    pub fn cast(self, ty: GenType) -> Self {
        Self::Cast(Box::new(self), ty)
    }
    pub fn field(self, name: &'static str) -> Self {
        Self::Field(Box::new(self), name)
    }
    pub fn index(self, key: Self) -> Self {
        Self::Index(Box::new(self), Box::new(key))
    }
    pub fn call(self, args: Vec<Self>) -> Self {
        Self::Call(Box::new(self), args.into_iter().map(|arg| (None, arg)).collect())
    }
}

impl fmt::Display for GenExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atom(value) => f.write_str(value),
            Self::Binary(lhs, op, rhs) => write!(f, "({lhs} {op} {rhs})"),
            Self::Unary(op, value) => write!(f, "({op}({value}))"),
            Self::Cast(value, ty) => write!(f, "(({value}) as {ty})"),
            Self::Field(base, field) => write!(f, "{base}.{field}"),
            Self::Index(base, key) => write!(f, "{base}[({key})]"),
            Self::Call(callee, args) => {
                write!(f, "{callee}(")?;
                separated(f, args, |f, (name, value)| {
                    if let Some(name) = name {
                        write!(f, "{name} = ")?;
                    }
                    write!(f, "{value}")
                })?;
                f.write_str(")")
            }
            Self::Struct(ty, fields) => {
                write!(f, "{ty}{{")?;
                separated(f, fields, |f, (name, value)| write!(f, "{name} = {value}"))?;
                f.write_str("}")
            }
            Self::Array(values) => {
                f.write_str("[")?;
                separated(f, values, |f, value| write!(f, "{value}"))?;
                f.write_str("]")
            }
            Self::Map(entries) => {
                f.write_str("{")?;
                separated(f, entries, |f, (key, value)| write!(f, "{key} = {value}"))?;
                f.write_str("}")
            }
            Self::Format(value) => write!(f, "f\"{{{value}}}\""),
        }
    }
}

fn separated<T>(
    f: &mut fmt::Formatter<'_>,
    values: &[T],
    render: impl Fn(&mut fmt::Formatter<'_>, &T) -> fmt::Result,
) -> fmt::Result {
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            f.write_str(", ")?;
        }
        render(f, value)?;
    }
    Ok(())
}

impl fmt::Display for GenLValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(name) => f.write_str(name),
            Self::Field(base, field) => write!(f, "{base}.{field}"),
            Self::Index(base, key) => write!(f, "{base}[({key})]"),
        }
    }
}

fn block(out: &mut String, depth: usize, stmts: &[GenStmt]) -> fmt::Result {
    let indent = "    ".repeat(depth);
    for stmt in stmts {
        write!(out, "{indent}")?;
        match stmt {
            GenStmt::Bind(name, ty, mutable, value) => {
                let keyword = if *mutable {
                    "var"
                } else {
                    "let"
                };
                writeln!(out, "{keyword} {name}: {ty} = {value}")?;
            }
            GenStmt::Assign(place, op, value) => writeln!(out, "{place} {op} {value}")?,
            GenStmt::If(cond, yes, no) => {
                writeln!(out, "if {cond} then")?;
                block(out, depth + 1, yes)?;
                if !no.is_empty() {
                    writeln!(out, "{indent}else")?;
                    block(out, depth + 1, no)?;
                }
                writeln!(out, "{indent}end")?;
            }
            GenStmt::Capture(opt, name, body) => {
                writeln!(out, "if {opt} |{name}| then")?;
                block(out, depth + 1, body)?;
                writeln!(out, "{indent}end")?;
            }
            GenStmt::For(names, range, body) => {
                writeln!(out, "for {} in {range} do", names.join(", "))?;
                block(out, depth + 1, body)?;
                writeln!(out, "{indent}end")?;
            }
            GenStmt::While(cond, body) => {
                writeln!(out, "while {cond} do")?;
                block(out, depth + 1, body)?;
                writeln!(out, "{indent}end")?;
            }
            GenStmt::Match(value, arms) => {
                writeln!(out, "match {value}")?;
                for (pattern, stmt) in arms {
                    writeln!(out, "{indent}    case {pattern} =>")?;
                    block(out, depth + 2, std::slice::from_ref(stmt))?;
                }
                writeln!(out, "{indent}end")?;
            }
            GenStmt::Effect(expr) => writeln!(out, "{expr}")?,
            GenStmt::Return(expr) => writeln!(out, "return {expr}")?,
        }
    }
    Ok(())
}

impl GenProgram {
    pub fn pretty_print(&self) -> String {
        let mut out = String::from(
            "struct Pt\n x: i64\n y: i64\nend\nstruct Item\n tag: i64\n name: str\nend\nref struct Box\n val: i64\n text: str\n arr: [..]i64\nend\nenum Kind\n A\n B\n C\nend\n",
        );
        for function in &self.0 {
            if function.name == "main" {
                out.push_str("pub ");
            }
            write!(out, "fn {}(", function.name).unwrap();
            for (index, (name, ty)) in function.params.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                write!(out, "{name}: {ty}").unwrap();
            }
            writeln!(out, ") -> {}", function.result).unwrap();
            block(&mut out, 1, &function.body).unwrap();
            out.push_str("end\n");
        }
        out
    }
}
