use super::{Hub, TerminalAbsence};
use crate::state::{Question, QuestionStatus};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(test)]
mod tests;

struct AnswerWait<'a> {
    active: &'a Mutex<HashMap<String, usize>>,
    id: String,
}
impl Drop for AnswerWait<'_> {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap();
        if let Some(count) = active.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.id);
            }
        }
    }
}
impl Hub {
    pub(super) async fn dismiss_question_batch(
        &self,
        batch_id: &str,
    ) -> Result<crate::state::QuestionBatchView> {
        let run_id = {
            let store = self.store.lock().unwrap();
            let batch = store
                .data
                .question_batches
                .iter()
                .find(|b| b.id == batch_id)
                .context("unknown batch")?;
            let open = batch
                .question_ids
                .iter()
                .any(|id| store.question(id).is_some_and(|q| q.status.is_open()));
            if !open {
                // Already closed: the store reports a batch closed by dismissal
                // and refuses one with nothing to dismiss, without any proof.
                drop(store);
                return self.store.lock().unwrap().dismiss_question_batch(batch_id);
            }
            batch.run_id.clone()
        };
        let run = self.recorded_run(&run_id)?;
        self.check_terminal_absence(&run, TerminalAbsence::Gone)
            .await
            .map_err(|error| anyhow::anyhow!("Dismiss refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        self.endpoint_for_run(&run)?;
        let view = {
            let mut store = self.store.lock().unwrap();
            Self::recheck_run_identity(&store, &run)?;
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.dismiss_question_batch(batch_id)?
        };
        self.answered.notify_waiters();
        Ok(view)
    }

    pub(super) async fn dismiss_question(&self, id: &str) -> Result<Question> {
        let run_id = {
            let store = self.store.lock().unwrap();
            let question = store.question(id).context("unknown question")?;
            if matches!(
                question.status,
                QuestionStatus::Dismissed | QuestionStatus::Withdrawn
            ) {
                return Ok(question.clone());
            }
            anyhow::ensure!(question.status.is_open(), "question was already delivered");
            question.run_id.clone()
        };
        let run = self.recorded_run(&run_id)?;
        self.check_terminal_absence(&run, TerminalAbsence::Gone)
            .await
            .map_err(|error| anyhow::anyhow!("Dismiss refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        self.endpoint_for_run(&run)?;
        let question = {
            let mut store = self.store.lock().unwrap();
            Self::recheck_run_identity(&store, &run)?;
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.dismiss_question(id)?
        };
        self.answered.notify_waiters();
        Ok(question)
    }

    /// The question, only if it belongs to `run_id`.
    pub(super) fn scoped_question(&self, run_id: &str, question_id: &str) -> Result<Question> {
        let store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        anyhow::ensure!(run.exited_ms.is_none() && !run.control_actions.iter().any(|a| a.action==crate::run_controls::Action::Exit && a.unsettled()), "Agent exited or exit remains uncertain; saved answers wait for explicit verified resume or owner reconciliation");
        match store.question(question_id) {
            Some(q) if q.run_id == run_id => Ok(q.clone()),
            _ => anyhow::bail!("run {run_id} has no question {question_id}"),
        }
    }

    /// Wait for the owner's answer, up to `wait`. Returns the question as it
    /// stands when the answer arrives or time runs out.
    pub(super) async fn wait_answer(
        &self,
        run_id: &str,
        question_id: &str,
        wait: Duration,
    ) -> Result<Question> {
        *self
            .active_waits
            .lock()
            .unwrap()
            .entry(question_id.into())
            .or_default() += 1;
        let _waiting = AnswerWait {
            active: &self.active_waits,
            id: question_id.into(),
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // Register before checking so an answer saved in between is not missed.
            let notified = self.answered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let q = self.scoped_question(run_id, question_id)?;
            if q.status != QuestionStatus::Waiting {
                return Ok(q);
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => return Ok(q),
            }
        }
    }
}
