mod ast;
mod r#gen;

use std::{env, fmt::Display, str::FromStr};

use crate::oracle::{DiffOutcome, ExpectedOutcome, TrapKind, diff_three_way};

fn number<T: FromStr>(name: &str) -> Option<T>
where
    T::Err: Display,
{
    match env::var(name) {
        Ok(value) => {
            Some(value.parse().unwrap_or_else(|err| panic!("invalid {name}={value:?}: {err}")))
        }
        Err(env::VarError::NotPresent) => None,
        Err(err) => panic!("invalid {name}: {err}"),
    }
}

#[test]
fn lunasmith_differential_suite() {
    let expected = ExpectedOutcome::Ok;
    let single = number::<u64>("LUNASMITH_SEED");
    let count = if single.is_some() {
        1
    } else {
        number::<usize>("LUNASMITH_SEEDS").unwrap_or(64)
    };
    assert!(count != 0, "LUNASMITH_SEEDS must be greater than zero");
    let mut failures = 0;
    let mut rejected = 0;
    let mut exhausted = 0;
    let start = std::time::Instant::now();
    for i in 0..count {
        let seed = single.unwrap_or(i as u64);
        let src = r#gen::generate(seed).pretty_print();
        let outcome = diff_three_way(&src);
        if expected.matches(&outcome) {
            continue;
        }
        failures += 1;
        match &outcome {
            DiffOutcome::OracleCompileError(_) | DiffOutcome::Unsupported(_) => rejected += 1,
            DiffOutcome::AgreeTrap {
                oracle: TrapKind::Fuel | TrapKind::StackOverflow,
                ..
            }
            | DiffOutcome::Mismatch {
                oracle: crate::oracle::OracleOutcome::Trap(TrapKind::Fuel | TrapKind::StackOverflow),
                ..
            } => exhausted += 1,
            _ => {}
        }
        eprintln!("LunaSmith seed {seed}, expected {expected:?}, got {outcome:?}\n{src}");
    }
    eprintln!(
        "LunaSmith: {}/{count} passed, {rejected} rejected by Oracle, {exhausted} exhausted resources, {:.3}s",
        count - failures,
        start.elapsed().as_secs_f64()
    );
    assert_eq!(failures, 0, "LunaSmith differential failures");
}
