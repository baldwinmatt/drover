//! A run's `drover_send_message` call (ADR 0013).

use super::*;
use crate::messages::MessageReceipt;

#[cfg(test)]
mod tests;

impl Hub {
    /// Queue a message behind the same gate as an owner prompt. The prompt
    /// timer delivers it.
    pub(super) async fn send_message(
        &self,
        from_run: &str,
        to_run: &str,
        message_id: &str,
        text: &str,
    ) -> Result<MessageReceipt> {
        let sent = self
            .store
            .lock()
            .unwrap()
            .message_receipt(from_run, message_id, to_run, text)?;
        if let Some(receipt) = sent {
            return Ok(receipt);
        }
        let recipient = self.recorded_run(to_run).context("unknown recipient run")?;
        let panes = self.host_panes(&recipient.host).await;
        let gate = self.prompt_gate(&recipient, &panes);
        anyhow::ensure!(
            gate.enabled,
            "the recipient cannot take input: {}",
            gate.reason
        );
        self.store
            .lock()
            .unwrap()
            .send_message(from_run, to_run, message_id, text)
    }
}
