//! Prompt history: ↑ on the composer's first line recalls earlier prompts of
//! this session, newest first; ↓ steps forward and back to the draft.

use super::*;

/// The next position, counted back from the newest prompt: `Some(None)` is
/// the draft, `None` means the key does nothing.
fn step(count: usize, current: Option<usize>, back: bool) -> Option<Option<usize>> {
    match (back, current) {
        (true, None) => (count > 0).then_some(Some(0)),
        (true, Some(index)) => (index + 1 < count).then_some(Some(index + 1)),
        (false, None) => None,
        (false, Some(0)) => Some(None),
        (false, Some(index)) => Some(Some(index - 1)),
    }
}

impl ChatView {
    /// The user's prompts, newest first, without repeats in a row.
    fn sent_prompts(&self) -> Vec<SharedString> {
        let mut prompts: Vec<SharedString> = Vec::new();
        for row in self.transcript.rows.iter().rev() {
            if let Row::User { text, .. } = row
                && !text.trim().is_empty()
                && prompts.last() != Some(text)
            {
                prompts.push(text.clone());
            }
        }
        prompts
    }

    pub(super) fn history_up(
        &mut self,
        _: &text_input::Up,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_history(true, window, cx);
    }

    pub(super) fn history_down(
        &mut self,
        _: &text_input::Down,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_history(false, window, cx);
    }

    fn step_history(&mut self, back: bool, window: &Window, cx: &mut Context<Self>) {
        // Other fields pass Up and Down on too; open menus and dialog choices own them.
        if !self.composer.read(cx).focus_handle(cx).is_focused(window)
            || !self.slash_matches(cx).is_empty()
            || self.dialog_takes_keys()
        {
            cx.propagate();
            return;
        }
        let prompts = self.sent_prompts();
        let text = self.composer.read(cx).text();
        // An edited recall is a new draft.
        let current = self
            .history
            .as_ref()
            .filter(|(index, _)| prompts.get(*index) == Some(&text))
            .map(|(index, _)| *index);
        let Some(next) = step(prompts.len(), current, back) else {
            return;
        };
        let draft = match (current, self.history.take()) {
            (Some(_), Some((_, draft))) => draft,
            _ => text,
        };
        let shown = match next {
            Some(index) => prompts[index].clone(),
            None => draft.clone(),
        };
        self.history = next.map(|index| (index, draft));
        self.composer
            .update(cx, |composer, cx| composer.set_text(shown, cx));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::step;

    #[test]
    fn steps_back_then_forward_to_the_draft() {
        assert_eq!(step(0, None, true), None);
        assert_eq!(step(2, None, true), Some(Some(0)));
        assert_eq!(step(2, Some(0), true), Some(Some(1)));
        assert_eq!(step(2, Some(1), true), None);
        assert_eq!(step(2, Some(1), false), Some(Some(0)));
        assert_eq!(step(2, Some(0), false), Some(None));
        assert_eq!(step(2, None, false), None);
    }
}
