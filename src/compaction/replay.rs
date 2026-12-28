//! Test-only comparisons between provider requests and reopened session history.

use crate::model::Message;
use crate::provider::Context;
use anyhow::{Context as _, Result, ensure};

#[derive(Default)]
pub(crate) struct Trace(std::sync::Mutex<Vec<Context<'static>>>);

impl Trace {
    pub(crate) fn capture(&self, context: &Context<'_>) -> crate::error::Result<()> {
        let snapshot = Context::owned(
            context.system_prompt.as_deref().map(str::to_owned),
            context.messages.to_vec(),
            context.tools.to_vec(),
        );
        self.0
            .lock()
            .map_err(|_| crate::Error::session("fixture trace poisoned"))?
            .push(snapshot);
        Ok(())
    }

    pub(crate) fn take(&self) -> Result<Vec<Context<'static>>> {
        let mut attempts = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("trace poisoned"))?;
        Ok(std::mem::take(&mut *attempts))
    }
}

pub(crate) fn verify(request: &[Message], saved: &[Message]) -> Result<()> {
    ensure!(
        serde_json::to_vec(request)? == serde_json::to_vec(saved)?,
        "provider replay drift"
    );
    Ok(())
}

/// Recreate the auxiliary request from the old rows, retaining its request clock.
pub(crate) fn verify_summary(
    request: &Context<'_>,
    prefix: &[crate::session::SessionMessage],
) -> Result<()> {
    use super::{SummaryPrompts, summary_prompt_text};
    use crate::model::{ContentBlock, TextContent, UserContent, UserMessage};

    let [Message::User(input)] = request.messages.as_ref() else {
        anyhow::bail!("expected one summary instruction");
    };
    let prompts = SummaryPrompts::default();
    ensure!(request.system_prompt.as_deref() == Some(prompts.system.as_str()));
    ensure!(request.tools.is_empty());
    let prompt = summary_prompt_text(prefix, None, None, &prompts);
    let expected = Message::User(UserMessage {
        content: UserContent::Blocks(vec![ContentBlock::Text(TextContent::new(prompt))]),
        timestamp: input.timestamp,
    });
    verify(&request.messages, &[expected])
}

/// After a manual fold or unfold, the next request must match the saved projection.
#[cfg(feature = "tui")]
pub(crate) async fn manual_prompt(
    handle: &mut crate::sdk::AgentSessionHandle,
    folded: bool,
    trace: &Trace,
) -> Result<()> {
    ensure!(trace.take()?.is_empty(), "reduction called the provider");
    let path = handle
        .with_session(|session| session.path.clone())
        .await?
        .context("manual reduction did not persist")?;
    let path = path.to_str().context("fixture path")?;
    let before = crate::session::Session::open(path).await?;
    ensure!(before.has_active_fold() == folded);
    let prior = before.try_to_messages_for_current_path()?;
    let reply = handle
        .prompt("follow up after manual reduction", |_| {})
        .await?;
    let after = crate::session::Session::open(path).await?;
    ensure!(after.has_active_fold() == folded);
    let mut saved = after.try_to_messages_for_current_path()?;
    let Some(Message::Assistant(last)) = saved.pop() else {
        anyhow::bail!("missing saved reply");
    };
    ensure!(serde_json::to_vec(&last)? == serde_json::to_vec(&reply)?);
    let Some((Message::User(_), prefix)) = saved.split_last() else {
        anyhow::bail!("missing follow-up");
    };
    verify(prefix, &prior)?;
    let attempts = trace.take()?;
    let [request] = attempts.as_slice() else {
        anyhow::bail!("expected a single follow-up");
    };
    verify(&request.messages, &saved)
}
