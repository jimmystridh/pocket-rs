//! Asking the user.

use anyhow::{Result, bail};

/// Asks the user things. Tests answer from a script.
pub trait Prompter: Send {
    /// A yes/no question.
    fn confirm(&mut self, question: &str, default: bool) -> Result<bool>;
    /// A line of text; empty input takes `default`.
    fn input(&mut self, prompt: &str, default: Option<&str>) -> Result<String>;
    /// A secret, not echoed.
    fn secret(&mut self, prompt: &str) -> Result<String>;
}

/// The terminal, through dialoguer. Without one (stdin is not a terminal) nothing can be
/// asked, and questions fail with how to answer them up front.
#[derive(Debug)]
pub struct Terminal {
    interactive: bool,
}

impl Terminal {
    pub fn new(interactive: bool) -> Self {
        Self { interactive }
    }

    fn require(&self, what: &str) -> Result<()> {
        if !self.interactive {
            bail!("{what} needs a terminal to ask on");
        }
        Ok(())
    }
}

impl Prompter for Terminal {
    fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
        if !self.interactive {
            bail!("{question}: cannot ask without a terminal; pass --yes to go ahead");
        }
        Ok(dialoguer::Confirm::new()
            .with_prompt(question)
            .default(default)
            .interact()?)
    }

    fn input(&mut self, prompt: &str, default: Option<&str>) -> Result<String> {
        self.require(prompt)?;
        let mut input = dialoguer::Input::<String>::new()
            .with_prompt(prompt)
            .allow_empty(true);
        if let Some(default) = default {
            input = input.default(default.to_owned());
        }
        Ok(input.interact_text()?.trim().to_owned())
    }

    fn secret(&mut self, prompt: &str) -> Result<String> {
        self.require(prompt)?;
        Ok(dialoguer::Password::new()
            .with_prompt(prompt)
            .allow_empty_password(true)
            .interact()?
            .trim()
            .to_owned())
    }
}

#[cfg(test)]
pub mod scripted {
    //! A [`Prompter`] that answers from a script.

    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use anyhow::{Result, anyhow};

    use super::Prompter;

    /// One answer.
    #[derive(Debug, Clone)]
    pub enum Answer {
        Yes,
        No,
        Text(String),
    }

    /// Answers in order; fails a question nobody scripted. Clones share the script and
    /// the record of what was asked.
    #[derive(Debug, Clone, Default)]
    pub struct Scripted {
        answers: Arc<Mutex<VecDeque<Answer>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Scripted {
        pub fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
            Self {
                answers: Arc::new(Mutex::new(answers.into_iter().collect())),
                asked: Arc::default(),
            }
        }

        pub fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }

        fn next(&self, question: &str) -> Result<Answer> {
            self.asked.lock().unwrap().push(question.to_owned());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow!("unscripted question: {question}"))
        }
    }

    impl Prompter for Scripted {
        fn confirm(&mut self, question: &str, _default: bool) -> Result<bool> {
            match self.next(question)? {
                Answer::Yes => Ok(true),
                Answer::No => Ok(false),
                other @ Answer::Text(_) => Err(anyhow!(
                    "{question}: expected yes or no, scripted {other:?}"
                )),
            }
        }

        fn input(&mut self, prompt: &str, default: Option<&str>) -> Result<String> {
            match self.next(prompt)? {
                Answer::Text(text) if text.is_empty() => Ok(default.unwrap_or_default().to_owned()),
                Answer::Text(text) => Ok(text),
                other => Err(anyhow!("{prompt}: expected text, scripted {other:?}")),
            }
        }

        fn secret(&mut self, prompt: &str) -> Result<String> {
            self.input(prompt, None)
        }
    }
}
