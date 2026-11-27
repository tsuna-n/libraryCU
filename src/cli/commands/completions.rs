use clap::CommandFactory;

#[derive(Debug, clap::Args)]
pub struct CompletionArgs {
    /// Shell to generate completions for
    #[arg(value_enum)]
    pub shell: clap_complete::Shell,
}

pub fn run(args: CompletionArgs) -> anyhow::Result<()> {
    clap_complete::generate(
        args.shell,
        &mut crate::cli::args::Cli::command(),
        "lbc",
        &mut std::io::stdout().lock(),
    );
    Ok(())
}
