//! CLI for the generator.

use std::process::ExitCode;

const USAGE: &str = "\
pegen — a language-agnostic PEG parser generator

usage:
    pegen check <grammar.peg>      parse and desugar, reporting any errors
    pegen dump-cst <grammar.peg>   print the surface syntax tree
    pegen dump-ir <grammar.peg>    print the flat, desugared IR
    pegen stats <grammar.peg>      summarise rule and alternative counts
    pegen gen-rust <grammar.peg>   generate a Rust parser on stdout
    pegen gen-python <grammar.peg> generate a Python parser on stdout

options:
    --trace                        emit tracing calls in the generated parser
    --runtime <path>               where the generated parser imports its runtime from
                                   (default `pegen::runtime`; `crate::runtime` for a
                                   parser compiled into this library)
";

fn main() -> ExitCode {
    let all: Vec<String> = std::env::args().skip(1).collect();
    let trace = all.iter().any(|a| a == "--trace");
    let runtime = match all.iter().position(|a| a == "--runtime") {
        Some(i) => match all.get(i + 1) {
            Some(v) => v.clone(),
            None => {
                eprintln!("error: --runtime needs a path");
                return ExitCode::FAILURE;
            }
        },
        None => pegen::backend::rust::Options::default().runtime,
    };
    // The value of `--runtime` is not a positional argument.
    let mut positional: Vec<&String> = Vec::new();
    let mut skip = false;
    for a in &all {
        if skip {
            skip = false;
            continue;
        }
        if a == "--runtime" {
            skip = true;
        } else if !a.starts_with("--") {
            positional.push(a);
        }
    }
    let (cmd, path) = match positional.as_slice() {
        [cmd, path] => (cmd.as_str(), path.as_str()),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    let source = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    match run(cmd, path, &source, trace, &runtime) {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprint!("{msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: &str, path: &str, source: &str, trace: bool, runtime: &str) -> Result<String, String> {
    let render = |d: pegen::Diagnostic| d.render(path, source);

    match cmd {
        "check" => {
            let ir = pegen::compile(source).map_err(render)?;
            Ok(format!(
                "ok: {} rules ({} declared, {} synthetic)\n",
                ir.rules.len(),
                ir.declared().count(),
                ir.synthetic().count(),
            ))
        }

        "dump-cst" => {
            let cst = pegen::meta::parse(source).map_err(render)?;
            Ok(format!("{cst:#?}\n"))
        }

        "dump-ir" => {
            let ir = pegen::compile(source).map_err(render)?;
            Ok(ir.dump())
        }

        "stats" => {
            let ir = pegen::compile(source).map_err(render)?;
            Ok(stats(&ir))
        }

        "gen-rust" => {
            let opts = pegen::backend::rust::Options {
                trace,
                runtime: runtime.to_string(),
                ..Default::default()
            };
            pegen::generate_rust(source, &opts).map_err(render)
        }

        "gen-python" => {
            let opts = pegen::backend::python::Options {
                trace,
                ..Default::default()
            };
            pegen::generate_python(source, &opts).map_err(render)
        }

        other => Err(format!("error: unknown command `{other}`\n\n{USAGE}")),
    }
}

fn stats(ir: &pegen::Ir) -> String {
    use pegen::ir::RuleKind;

    let count = |k: RuleKind| ir.rules.iter().filter(|r| r.kind == k).count();
    let alts: usize = ir.rules.iter().map(|r| r.alts.len()).sum();
    let items: usize = ir
        .rules
        .iter()
        .flat_map(|r| &r.alts)
        .map(|a| a.items.len())
        .sum();
    let actions = ir
        .rules
        .iter()
        .flat_map(|r| &r.alts)
        .filter(|a| a.action.is_some())
        .count();

    let synthetic = ir.synthetic().count();
    let pct = if ir.rules.is_empty() {
        0.0
    } else {
        100.0 * synthetic as f64 / ir.rules.len() as f64
    };

    format!(
        "rules          {total:>6}\n\
         \x20 declared     {declared:>6}\n\
         \x20 synthetic    {synthetic:>6}  ({pct:.0}%)\n\
         \x20   _loop0     {loop0:>6}\n\
         \x20   _loop1     {loop1:>6}\n\
         \x20   _gather    {gather:>6}\n\
         \x20   _tmp       {tmp:>6}\n\
         alternatives   {alts:>6}\n\
         items          {items:>6}\n\
         actions        {actions:>6}\n\
         memo rules     {memo:>6}\n\
         error rules    {invalid:>6}\n",
        total = ir.rules.len(),
        declared = ir.declared().count(),
        synthetic = synthetic,
        pct = pct,
        loop0 = count(RuleKind::Loop0),
        loop1 = count(RuleKind::Loop1),
        gather = count(RuleKind::Gather),
        tmp = count(RuleKind::Tmp),
        alts = alts,
        items = items,
        actions = actions,
        memo = ir.rules.iter().filter(|r| r.memo).count(),
        invalid = ir.rules.iter().filter(|r| r.second_pass_only).count(),
    )
}
