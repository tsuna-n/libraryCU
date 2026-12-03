use anyhow::Result;

use super::{
    args::{BackupCommand, Cli, Command},
    commands,
};

pub fn dispatch(cli: Cli) -> Result<()> {
    crate::output::configure(cli.quiet, cli.no_color);
    match cli.command {
        Command::Setup(args) => commands::setup::run(args),
        Command::Add(args) => commands::entries::add(*args),
        Command::Learn(args) => commands::learn::run(*args),
        Command::Export(args) => commands::transfer::export(args),
        Command::Import(args) => commands::transfer::import(args),
        Command::Backup { command } => match command {
            BackupCommand::Create(args) => commands::transfer::export(args),
            BackupCommand::Restore(args) => commands::transfer::import(args),
        },
        Command::List(args) => commands::entries::list(args),
        Command::Inspect(args) => commands::entries::inspect(args),
        Command::Edit(args) => commands::entries::edit(args),
        Command::Index(args) => commands::entries::index(args),
        Command::Ask(args) => commands::ask::run(args),
        Command::Chat(args) => commands::chat::run(args),
        Command::History { command } => commands::history::run(command),
        Command::Scan(args) => commands::scan::run(args),
        Command::Explain(args) => commands::explain::run(args),
        Command::Fix(args) => commands::fix::run(args),
        Command::ApplyProposal(args) => commands::fix::apply_proposal(args),
        Command::Rollback(args) => commands::fix::rollback(args),
        Command::Search(args) => commands::search::run(args),
        Command::Context(args) => commands::context::run(args),
        Command::Graph(args) => commands::graph::run(args),
        Command::Ingest(args) => commands::ingest::run(args),
        Command::Eval(args) => commands::eval::run(args),
        Command::Mcp(args) => crate::mcp::run(args),
        Command::Tui(args) => commands::tui::run(args, cli.no_color),
        Command::Completions(args) => commands::completions::run(args),
        Command::Config { command } => commands::config::run(command),
        Command::Doctor(args) => commands::doctor::run(args),
        Command::Knowledge { command } => commands::knowledge::run(command),
    }
}
