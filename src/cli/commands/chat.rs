use std::{
    collections::VecDeque,
    io::{self, BufRead, IsTerminal, Read, Write},
};

use anyhow::Result;

use crate::{answer, cli::args::ChatArgs, config, history, knowledge, output};

const MAX_HISTORY_MESSAGES: usize = 12;
const MAX_HISTORY_CHARS: usize = 16_000;

pub fn run(args: ChatArgs) -> Result<()> {
    let loaded = config::load()?;
    let project = crate::scanner::find_project_root(&args.project)?;
    let mut session = knowledge::retrieval::KnowledgeSession::new(
        &project,
        knowledge::retrieval::RetrievalScope::All,
    )?;
    let persistent = loaded.config.memory.mode == "persistent";
    let mut session_history: VecDeque<String> = if persistent {
        history::load()?.into()
    } else {
        VecDeque::new()
    };
    let mut history_chars: usize = session_history.iter().map(String::len).sum();
    if !output::is_quiet() && io::stdin().is_terminal() {
        eprintln!("libraryCube chat — /clear clears history; /exit ends the session");
    }
    loop {
        if !output::is_quiet() && io::stdin().is_terminal() {
            eprint!("> ");
            io::stderr().flush()?;
        }
        let mut line = String::new();
        let count = io::stdin()
            .lock()
            .take((crate::knowledge::retrieval::MAX_QUERY_BYTES + 2) as u64)
            .read_line(&mut line)?;
        if count == 0 {
            break;
        }
        if line.trim_end_matches(['\r', '\n']).len() > crate::knowledge::retrieval::MAX_QUERY_BYTES
        {
            anyhow::bail!("chat question exceeds 8 KB; use a shorter question");
        }
        let question = line.trim();
        if question == "/exit" {
            break;
        }
        if question == "/clear" {
            session_history.clear();
            history_chars = 0;
            if persistent {
                history::clear()?;
            }
            println!("Chat history cleared.");
            continue;
        }
        if question.is_empty() {
            continue;
        }
        let report = answer::answer_with_session(
            &mut session,
            question,
            &loaded.config.output,
            &loaded.config.scanner,
        )?;
        println!("{}", report.offline_answer);
        for warning in &report.warnings {
            output::warning(&format!("Invalid knowledge document: {warning}"));
        }
        if persistent {
            let user_msg = format!("User: {}", report.question);
            let assistant_msg = format!("Assistant: {}", report.offline_answer);
            history_chars += user_msg.len() + assistant_msg.len();
            session_history.push_back(user_msg);
            session_history.push_back(assistant_msg);
            while session_history.len() > MAX_HISTORY_MESSAGES || history_chars > MAX_HISTORY_CHARS
            {
                if let Some(evicted) = session_history.pop_front() {
                    history_chars = history_chars.saturating_sub(evicted.len());
                }
            }
            let (front, back) = session_history.as_slices();
            let snapshot: Vec<String> = front.iter().chain(back.iter()).cloned().collect();
            history::save(&snapshot)?;
        }
    }
    Ok(())
}
