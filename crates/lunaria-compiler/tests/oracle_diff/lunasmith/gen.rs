use std::collections::HashSet;

use super::ast::{GenExpr as E, GenFn, GenLValue as L, GenProgram, GenStmt as S, GenType as T};
use T::*;

const TYPES: [T; 16] = [
    I64, F64, Bool, Str, Pt, Item, Box, OptInt, OptStr, ArrayInt, ArrayItem, IntInt, IntStr,
    StrInt, StrItem, StrStr,
];
const INTS: [i64; 10] = [0, 1, -1, 2, 7, 100, 200, 255, i64::MAX, i64::MIN];
const STRINGS: [&str; 7] = [
    "",
    "luna",
    "abcdefghijklm",
    "abcdefghijklmn",
    "abcdefghijklmno",
    "pqrstuvwxyzabcd",
    "abcdefghijklmnop",
];
const HELPERS: [&str; 3] = ["leaf", "other", "third"];

struct SplitMix64(u64);

impl SplitMix64 {
    fn pick(&mut self, len: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((z ^ (z >> 31)) % len as u64) as usize
    }

    fn choose<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.pick(list.len())]
    }
}

#[derive(Clone)]
struct Local {
    name: String,
    ty: T,
    mutable: bool,
}

impl Local {
    fn value(&self) -> E {
        E::atom(&self.name)
    }
}

struct Generator {
    rng: SplitMix64,
    scopes: Vec<Vec<Local>>,
    next: usize,
    loop_depth: usize,
}

fn int(value: i64) -> E {
    if value == i64::MIN {
        E::atom(-i64::MAX).binary("-", E::atom(1))
    } else {
        E::atom(value)
    }
}

fn string(value: &str) -> E {
    E::atom(format!("{value:?}"))
}

fn map_types(ty: T) -> Option<(T, T)> {
    Some(match ty {
        IntInt => (I64, I64),
        IntStr => (I64, Str),
        StrInt => (Str, I64),
        StrItem => (Str, Item),
        StrStr => (Str, Str),
        _ => return None,
    })
}

fn element(ty: T) -> T {
    if ty == ArrayInt {
        I64
    } else {
        Item
    }
}
fn key(ty: T) -> E {
    if ty == I64 {
        int(7)
    } else {
        string("luna-key-abcdefgh")
    }
}
fn payload(ty: T) -> T {
    if ty == OptInt {
        I64
    } else {
        Str
    }
}

fn accumulate(value: E) -> S {
    S::Assign(L::Local("acc".into()), "+=", value)
}

impl Generator {
    fn name(&mut self) -> String {
        self.next += 1;
        format!("v{}", self.next)
    }

    fn add(&mut self, name: String, ty: T, mutable: bool) {
        self.scopes.last_mut().unwrap().push(Local {
            name,
            ty,
            mutable,
        });
    }

    fn bind(&mut self, ty: T, mutable: bool, value: E) -> S {
        let name = if self.scopes.len() > 1 && self.rng.pick(3) == 0 {
            let current: HashSet<&str> =
                self.scopes.last().unwrap().iter().map(|v| v.name.as_str()).collect();
            let outer: Vec<String> = self.scopes[..self.scopes.len() - 1]
                .iter()
                .flatten()
                .filter(|v| v.name != "acc" && !current.contains(v.name.as_str()))
                .map(|v| v.name.clone())
                .collect();
            if outer.is_empty() {
                self.name()
            } else {
                outer[self.rng.pick(outer.len())].clone()
            }
        } else {
            self.name()
        };
        self.add(name.clone(), ty, mutable);
        S::Bind(name, ty, mutable, value)
    }

    fn local(&mut self, filter: impl Fn(&Local) -> bool) -> Option<Local> {
        let mut seen = HashSet::new();
        let mut choices = Vec::new();
        for scope in self.scopes.iter().rev() {
            for v in scope.iter().rev() {
                if seen.insert(v.name.as_str()) && filter(v) {
                    choices.push(v);
                }
            }
        }
        (!choices.is_empty()).then(|| choices[self.rng.pick(choices.len())].clone())
    }

    fn base(&mut self, ty: T, depth: usize) -> E {
        let mut val = |ty| self.expr(ty, depth.saturating_sub(1));
        match ty {
            I64 => int(self.rng.choose(&INTS)),
            F64 => E::atom(self.rng.choose(&["0.0", "0.5", "-1.25", "7.75", "200.25"])),
            Bool => E::atom(self.rng.pick(2) == 0),
            Str => string(self.rng.choose(&STRINGS)),
            Pt => E::Struct(Pt, vec![("x", val(I64)), ("y", val(I64))]),
            Item => E::Struct(Item, vec![("tag", val(I64)), ("name", val(Str))]),
            Box => {
                E::Struct(Box, vec![("val", val(I64)), ("text", val(Str)), ("arr", val(ArrayInt))])
            }
            ArrayInt | ArrayItem => E::Array(vec![val(element(ty)), val(element(ty))]),
            OptInt | OptStr => {
                if self.rng.pick(2) == 0 {
                    E::atom("nil")
                } else {
                    self.expr(payload(ty), depth.saturating_sub(1))
                }
            }
            _ => {
                let (kt, vt) = map_types(ty).unwrap();
                E::Map(vec![(key(kt), val(vt))])
            }
        }
    }

    fn expr(&mut self, ty: T, depth: usize) -> E {
        if self.rng.pick(3) == 0
            && let Some(local) = self.local(|v| v.ty == ty)
        {
            return local.value();
        }
        if depth == 0 || self.rng.pick(3) == 0 {
            return self.base(ty, depth);
        }
        let next = depth - 1;
        match ty {
            I64 => {
                if self.rng.pick(3) == 0
                    && let Some(v) = self.local(|v| {
                        matches!(v.ty, Pt | Item | ArrayInt | IntInt | StrInt | StrItem | OptInt)
                    })
                {
                    let e = v.value();
                    return match v.ty {
                        Pt => e.field("x"),
                        Item => e.field("tag"),
                        ArrayInt => e.index(int(0)),
                        OptInt => e.binary("??", int(0)),
                        IntInt => e.index(key(I64)),
                        StrItem => e.index(key(Str)).field("tag"),
                        _ => e.index(key(Str)),
                    };
                }
                let op = self.rng.choose(&["+", "-", "*", "/", "%", "|", "&", "^", "<<", ">>"]);
                let lhs = self.expr(I64, next);
                let rhs = self.expr(I64, next);
                lhs.binary(
                    op,
                    if matches!(op, "/" | "%") {
                        rhs.binary("|", int(1))
                    } else {
                        rhs
                    },
                )
            }
            F64 => {
                if self.rng.pick(3) == 0 {
                    return self.expr(I64, next).cast(ty);
                }
                let op = self.rng.choose(&["+", "-", "*"]);
                self.expr(ty, next).binary(op, self.expr(ty, next))
            }
            Bool => match self.rng.pick(5) {
                0 => self.expr(I64, next).cast(Bool),
                1 => E::Unary("not ", std::boxed::Box::new(self.expr(Bool, next))),
                2 => self.expr(Str, next).binary("==", self.expr(Str, next)),
                3 => self.expr(I64, next).binary("<", self.expr(I64, next)),
                _ => {
                    let op = self.rng.choose(&["and", "or"]);
                    self.expr(Bool, next).binary(op, self.expr(Bool, next))
                }
            },
            Str => match self.rng.pick(4) {
                0 if let Some(v) = self.local(|v| v.ty == OptStr) => {
                    v.value().binary("??", string("luna"))
                }
                1 => E::atom("arc_str").call(vec![self.expr(Str, next)]),
                _ => self.expr(Str, next).binary("+", self.expr(Str, next)),
            },
            Item => {
                if self.rng.pick(2) == 0 {
                    E::atom("arc_item").call(vec![self.expr(Item, next)])
                } else {
                    self.base(ty, depth)
                }
            }
            OptInt | OptStr => {
                if ty == OptStr && self.rng.pick(3) == 0 {
                    return E::atom("arc_opt").call(vec![self.expr(OptStr, next)]);
                }
                let vt = payload(ty);
                if let Some(v) = self.local(|v| map_types(v.ty).is_some_and(|(_, t)| t == vt)) {
                    let (kt, _) = map_types(v.ty).unwrap();
                    let k = if self.rng.pick(2) == 0 {
                        key(kt)
                    } else if kt == I64 {
                        int(99)
                    } else {
                        string("miss")
                    };
                    return v.value().field("get").call(vec![k]);
                }
                self.base(ty, depth)
            }
            _ => self.base(ty, depth),
        }
    }

    fn observe(&self, e: E, ty: T) -> E {
        // Equal-length strings in the pool make the content comparisons observable.
        match ty {
            I64 => e,
            F64 | Bool => e.cast(I64),
            Str => STRINGS.iter().copied().fold(e.clone().field("len"), |acc, candidate| {
                acc.binary("*", int(3))
                    .binary("+", e.clone().binary("==", string(candidate)).cast(I64))
            }),
            Pt => e.clone().field("x").binary("*", int(31)).binary("+", e.field("y")),
            Item => e.clone().field("tag").binary("+", self.observe(e.field("name"), Str)),
            Box => e
                .clone()
                .field("val")
                .binary("+", self.observe(e.clone().field("text"), Str))
                .binary("+", self.observe(e.field("arr"), ArrayInt)),
            OptInt | OptStr => {
                let vt = payload(ty);
                self.observe(
                    e.binary(
                        "??",
                        if vt == I64 {
                            int(17)
                        } else {
                            string("missing")
                        },
                    ),
                    vt,
                )
            }
            ArrayInt | ArrayItem => {
                e.clone().field("len").binary("+", self.observe(e.index(int(0)), element(ty)))
            }
            _ => {
                let (kt, vt) = map_types(ty).unwrap();
                e.clone().field("len").binary("+", self.observe(e.index(key(kt)), vt))
            }
        }
    }

    fn assignment(&mut self) -> S {
        let Some(v) = self.local(|v| v.mutable) else {
            return accumulate(self.expr(I64, 2));
        };
        let e = v.value();
        let (place, ty) = match v.ty {
            Pt => (L::Field(e, self.rng.choose(&["x", "y"])), I64),
            Item if self.rng.pick(2) == 0 => (L::Field(e, "tag"), I64),
            Item => (L::Field(e, "name"), Str),
            Box => match self.rng.pick(3) {
                0 => (L::Field(e, "val"), I64),
                1 => (L::Field(e, "text"), Str),
                _ => (L::Index(e.field("arr"), int(0)), I64),
            },
            ArrayInt | ArrayItem => (L::Index(e, int(0)), element(v.ty)),
            StrItem if self.rng.pick(2) == 0 => (L::Field(e.index(key(Str)), "tag"), I64),
            _ if let Some((kt, vt)) = map_types(v.ty) => (L::Index(e, key(kt)), vt),
            _ => (L::Local(v.name), v.ty),
        };
        let op = if ty == I64 {
            self.rng.choose(&["=", "+=", "-=", "*="])
        } else {
            "="
        };
        S::Assign(place, op, self.expr(ty, 2))
    }

    fn nested(&mut self, depth: usize, locals: Vec<(String, T)>) -> Vec<S> {
        self.scopes.push(Vec::new());
        let mut body = Vec::new();
        for (name, ty) in locals {
            self.add(name.clone(), ty, false);
            body.push(accumulate(self.observe(E::atom(name), ty)));
        }
        for _ in 0..1 + self.rng.pick(2) {
            body.extend(self.statement(depth));
        }
        self.scopes.pop();
        body
    }

    fn statement(&mut self, depth: usize) -> Vec<S> {
        let stmt = match self.rng.pick(if depth == 0 {
            if self.loop_depth > 0 {
                4
            } else {
                3
            }
        } else {
            7
        }) {
            0 => {
                let ty = self.rng.choose(&TYPES);
                let mutable = self.rng.pick(2) == 0;
                let value = self.expr(ty, 3);
                return vec![
                    self.bind(ty, mutable, value),
                    accumulate(
                        self.observe(self.scopes.last().unwrap().last().unwrap().value(), ty),
                    ),
                ];
            }
            1 => self.assignment(),
            2 => {
                if let Some(array) = self.local(|v| v.ty == ArrayInt) {
                    S::Effect(array.value().field("push").call(vec![self.expr(I64, 2)]))
                } else {
                    accumulate(self.expr(I64, 2))
                }
            }
            3 if depth == 0 => {
                if self.rng.pick(2) == 0 {
                    S::Break
                } else {
                    S::Continue
                }
            }
            3 => {
                let (cond, invert) = if self.rng.pick(100) < 15 {
                    self.short_circuit()
                } else {
                    (self.expr(Bool, 3), false)
                };
                let yes = self.nested(depth - 1, vec![]);
                let no = self.nested(depth - 1, vec![]);
                if invert {
                    S::If(cond, no, yes)
                } else {
                    S::If(cond, yes, no)
                }
            }
            4 => {
                let name = self.name();
                let condition =
                    E::atom(&name).binary("<", int(3)).binary("and", self.expr(Bool, 2));
                self.loop_depth += 1;
                let mut body = vec![S::Assign(L::Local(name.clone()), "+=", int(1))];
                body.extend(self.nested(depth - 1, vec![]));
                self.loop_depth -= 1;
                return vec![S::Bind(name, I64, true, int(0)), S::While(condition, body)];
            }
            5 => {
                let ty = self.rng.choose(&[OptInt, OptStr]);
                let value = self.expr(ty, 2);
                let binding = self.bind(ty, false, value);
                let opt = self.scopes.last().unwrap().last().unwrap().value();
                let capture = self.name();
                let body = self.nested(depth - 1, vec![(capture.clone(), payload(ty))]);
                return vec![binding, S::Capture(opt, capture, body)];
            }
            _ => {
                if self.loop_depth > 0 && self.rng.pick(2) == 0 {
                    if self.rng.pick(2) == 0 {
                        S::Break
                    } else {
                        S::Continue
                    }
                } else {
                    accumulate(self.expr(I64, 2))
                }
            }
        };
        vec![stmt]
    }

    fn short_circuit(&mut self) -> (E, bool) {
        if let Some(v) = self.local(|v| v.ty == ArrayInt)
            && self.rng.pick(2) == 0
        {
            return (
                E::atom(true).binary("or", v.value().index(int(999)).binary("==", int(0))),
                true,
            );
        }
        (E::atom(false).binary("and", int(1).binary("/", int(0)).binary("==", int(0))), false)
    }

    fn overwrite_strings(&mut self, body: &mut Vec<S>) {
        let ty = self.rng.choose(&[IntStr, StrStr]);
        let (kt, _) = map_types(ty).unwrap();
        let key = key(kt);
        body.push(self.bind(ty, true, E::Map(vec![(key.clone(), string(STRINGS[4]))])));
        let map = self.scopes.last().unwrap().last().unwrap().value();
        let index = self.name();
        let new = string("heap string prefix ").binary("+", string("1"));
        body.push(S::Bind(index.clone(), I64, true, int(0)));
        body.push(S::While(
            E::atom(&index).binary("<", int(3)),
            vec![
                S::Assign(L::Local(index), "+=", int(1)),
                S::Assign(L::Index(map.clone(), key.clone()), "=", new),
                accumulate(
                    map.clone()
                        .index(key.clone())
                        .binary("==", string("heap string prefix 1"))
                        .cast(I64),
                ),
            ],
        ));
    }
}

pub(super) fn generate(seed: u64) -> GenProgram {
    let mut g = Generator {
        rng: SplitMix64(seed),
        scopes: vec![Vec::new()],
        next: 0,
        loop_depth: 0,
    };
    let helper_count = 1 + g.rng.pick(3);
    let mut functions = Vec::new();
    let mut body = vec![S::Bind("acc".into(), I64, true, int(0))];
    for &name in &HELPERS[..helper_count] {
        let op = g.rng.choose(&["+", "-", "*"]);
        functions.push(GenFn {
            name,
            params: vec![("a", I64), ("b", I64)],
            result: I64,
            body: vec![S::Return(E::atom("a").binary(op, E::atom("b")))],
        });
        let args = vec![g.expr(I64, 2), g.expr(I64, 2)];
        body.push(accumulate(E::atom(name).call(args)));
    }
    functions.push(GenFn {
        name: "point",
        params: vec![("x", I64)],
        result: Pt,
        body: vec![S::Return(E::Struct(Pt, vec![("x", E::atom("x")), ("y", int(9))]))],
    });
    functions.push(GenFn {
        name: "arc_str",
        params: vec![("s", Str)],
        result: Str,
        body: vec![S::Return(E::atom("s").binary("+", string("!")))],
    });
    functions.push(GenFn {
        name: "arc_item",
        params: vec![("it", Item)],
        result: Item,
        body: vec![S::Return(E::Struct(
            Item,
            vec![
                ("tag", E::atom("it").field("tag").binary("+", int(1))),
                ("name", E::atom("it").field("name").binary("+", string("?"))),
            ],
        ))],
    });
    functions.push(GenFn {
        name: "arc_opt",
        params: vec![("o", OptStr)],
        result: OptStr,
        body: vec![
            S::Capture(
                E::atom("o"),
                "s".into(),
                vec![S::Return(E::atom("s").binary("+", string(".")))],
            ),
            S::Return(E::atom("nil")),
        ],
    });
    body.push(accumulate(E::atom("point").call(vec![g.expr(I64, 2)]).field("x")));
    g.overwrite_strings(&mut body);
    for _ in 0..7 {
        let ty = g.rng.choose(&TYPES);
        let value = g.expr(ty, 3);
        body.push(g.bind(ty, true, value));
    }
    for _ in 0..8 {
        body.extend(g.statement(3));
    }
    for v in &g.scopes[0] {
        let acc = E::atom("acc").binary("*", int(31)).binary("+", g.observe(v.value(), v.ty));
        body.push(S::Assign(L::Local("acc".into()), "=", acc));
    }
    body.push(S::Return(E::atom("acc")));
    functions.push(GenFn {
        name: "main",
        params: vec![],
        result: I64,
        body,
    });
    GenProgram(functions)
}
