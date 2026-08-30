//! CLI for the generator.
//!
//! Generating a parser is the whole point of the tool, so it is the bare form:
//! `pegen grammar.peg -t python`. The rest are subcommands because they exist to inspect
//! the pipeline rather than to produce anything.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "pegen",
    version,
    about = "A language-agnostic PEG parser generator",
    // Without this, `pegen check foo.peg` would also try to read `check` as a grammar.
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Cli {
    /// The grammar to generate a parser from.
    #[arg(value_name = "GRAMMAR.peg", required = true)]
    grammar: Option<PathBuf>,

    /// Language to generate a parser in.
    #[arg(short, long, value_enum, required = true)]
    target: Option<Target>,

    /// Write the parser here instead of to stdout.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,

    #[command(flatten)]
    opts: GenOpts,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Args)]
struct GenOpts {
    /// Emit tracing calls in the generated parser.
    #[arg(long)]
    trace: bool,

    /// Where the generated parser imports its runtime from. The default suits a parser
    /// used as a library; `crate::runtime` suits one compiled into pegen itself.
    #[arg(long, value_name = "PATH")]
    runtime: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Rust,
    Python,
}

#[derive(Subcommand)]
enum Command {
    /// Parse and desugar, reporting any errors.
    Check { grammar: PathBuf },
    /// Print the surface syntax tree.
    DumpCst { grammar: PathBuf },
    /// Print the flat, desugared IR.
    DumpIr { grammar: PathBuf },
    /// Summarise rule and alternative counts.
    Stats { grammar: PathBuf },
    /// Write out the runtime library a generated parser needs.
    ///
    /// The copy is built into this binary, so it always matches the parsers this binary
    /// generates — and is reachable when the source tree it came from is not.
    Runtime {
        /// Language whose runtime to write.
        #[arg(short, long, value_enum)]
        target: Target,
        /// Directory to write it into, created if it is not there.
        #[arg(value_name = "DIR", default_value = ".")]
        dir: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match &cli.command {
        Some(cmd) => inspect(cmd),
        None => generate(&cli),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprint!("{msg}");
            ExitCode::FAILURE
        }
    }
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|e| format!("error: cannot read {}: {e}\n", path.display()))
}

fn generate(cli: &Cli) -> Result<(), String> {
    let path = cli.grammar.as_deref().expect("clap requires it");
    let source = read(path)?;
    let render = |d: pegen::Diagnostic| d.render(&path.display().to_string(), &source);

    let trace = cli.opts.trace;
    let out = match cli.target.expect("clap requires it") {
        Target::Rust => {
            let mut opts = pegen::backend::rust::Options { trace, ..Default::default() };
            if let Some(rt) = &cli.opts.runtime {
                opts.runtime = rt.clone();
            }
            pegen::generate_rust(&source, &opts).map_err(render)?
        }
        Target::Python => {
            let mut opts = pegen::backend::python::Options { trace, ..Default::default() };
            if let Some(rt) = &cli.opts.runtime {
                opts.runtime = rt.clone();
            }
            pegen::generate_python(&source, &opts).map_err(render)?
        }
    };

    match &cli.output {
        None => print!("{out}"),
        Some(to) => std::fs::write(to, out)
            .map_err(|e| format!("error: cannot write {}: {e}\n", to.display()))?,
    }
    Ok(())
}

/// Write the runtime out, and say where it went and how to reach it: an import that does
/// not resolve is the whole reason this command exists.
fn runtime(target: Target, dir: &Path) -> Result<(), String> {
    let (name, code, hint) = match target {
        Target::Rust => (
            pegen::backend::rust::RUNTIME_FILE,
            pegen::backend::rust::RUNTIME,
            "declare it with `mod pegen_runtime;` and generate with \
             `--runtime crate::pegen_runtime`",
        ),
        Target::Python => (
            pegen::backend::python::RUNTIME_FILE,
            pegen::backend::python::RUNTIME,
            "put its directory on PYTHONPATH, or keep it beside the generated parser",
        ),
    };

    std::fs::create_dir_all(dir)
        .map_err(|e| format!("error: cannot create {}: {e}\n", dir.display()))?;
    let path = dir.join(name);
    std::fs::write(&path, code)
        .map_err(|e| format!("error: cannot write {}: {e}\n", path.display()))?;

    println!("wrote {}", path.display());
    println!("note: {hint}");
    Ok(())
}

fn inspect(cmd: &Command) -> Result<(), String> {
    let path = match cmd {
        Command::Check { grammar }
        | Command::DumpCst { grammar }
        | Command::DumpIr { grammar }
        | Command::Stats { grammar } => grammar,
        Command::Runtime { target, dir } => return runtime(*target, dir),
    };
    let source = read(path)?;
    let render = |d: pegen::Diagnostic| d.render(&path.display().to_string(), &source);

    let out = match cmd {
        Command::Check { .. } => {
            let ir = pegen::compile(&source).map_err(render)?;
            format!(
                "ok: {} rules ({} declared, {} synthetic)\n",
                ir.rules.len(),
                ir.declared().count(),
                ir.synthetic().count(),
            )
        }
        Command::DumpCst { .. } => {
            let cst = pegen::meta::parse(&source).map_err(render)?;
            format!("{cst:#?}\n")
        }
        Command::DumpIr { .. } => pegen::compile(&source).map_err(render)?.dump(),
        Command::Stats { .. } => stats(&pegen::compile(&source).map_err(render)?),
        Command::Runtime { .. } => unreachable!("it has no grammar, and returned above"),
    };
    print!("{out}");
    Ok(())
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
