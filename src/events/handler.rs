use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::app::actions::Action;
use crate::app::state::{
    AddPartitionsFormState, AlterConfigFormState, AppState, ModalType, PurgeTopicFormState, Screen,
};
use crate::events::key_bindings::{
    global_key_binding, help_key_binding, modal_key_binding, screen_key_binding,
};

pub struct EventHandler;

impl EventHandler {
    /// Convert a crossterm event to an Action
    pub fn handle_event(event: Event, state: &AppState) -> Option<Action> {
        match event {
            Event::Key(key) => Self::handle_key_event(key, state),
            Event::Resize(width, height) => Some(Action::Resize(width, height)),
            Event::Mouse(_) => None, // Mouse events not handled for now
            Event::FocusGained | Event::FocusLost => None,
            Event::Paste(_) => None, // Paste not handled for now
        }
    }

    /// Handle keyboard events
    pub fn handle_key_event(key: KeyEvent, state: &AppState) -> Option<Action> {
        // Only handle key press events (not release or repeat)
        // This ensures consistent behavior across platforms
        if key.kind != KeyEventKind::Press {
            return None;
        }

        // 1. If help is shown, handle help-specific keys
        if state.ui_state.show_help {
            return help_key_binding(key);
        }

        // 2. If a modal is open, handle modal-specific keys
        if let Some(ref modal) = state.ui_state.active_modal {
            return modal_key_binding(key, modal);
        }

        if !state.ui_state.sidebar_focused && key.code == KeyCode::Tab
            && key.modifiers == KeyModifiers::NONE
        {
            match state.active_screen {
                Screen::TopicDetails { .. } => return Some(Action::SwitchTopicDetailTab),
                Screen::ConsumerGroupDetails { .. } => return Some(Action::SwitchConsumerGroupDetailTab),
                _ => {}
            }
        }

        // 3. Try global key bindings first
        if let Some(action) = global_key_binding(key) {
            return Some(action);
        }

        // 4. Handle state-dependent keys for TopicDetails
        if let Some(action) = Self::topic_details_keys(key, state) {
            return Some(action);
        }

        // 5. Try screen-specific key bindings
        screen_key_binding(&state.active_screen, key, state.ui_state.sidebar_focused)
    }

    fn topic_details_keys(key: KeyEvent, state: &AppState) -> Option<Action> {
        if state.ui_state.sidebar_focused || key.modifiers != KeyModifiers::NONE {
            return None;
        }
        let Screen::TopicDetails { topic_name } = &state.active_screen else {
            return None;
        };

        match key.code {
            KeyCode::Char('p') => {
                // Add partitions - need current partition count
                let current_count = state.topics_state.current_detail
                    .as_ref()
                    .filter(|d| d.name == *topic_name)
                    .map(|d| d.partitions.len() as i32)?;
                Some(Action::ShowModal(ModalType::AddPartitionsForm(
                    AddPartitionsFormState::new(topic_name.clone(), current_count)
                )))
            }
            KeyCode::Char('e') => {
                // Edit config - need current config
                let configs = state.topics_state.current_detail
                    .as_ref()
                    .filter(|d| d.name == *topic_name && !d.config.is_empty())
                    .map(|d| d.config.clone())?;
                Some(Action::ShowModal(ModalType::AlterConfigForm(
                    AlterConfigFormState::new(topic_name.clone(), configs)
                )))
            }
            KeyCode::Char('x') => {
                // Purge topic
                Some(Action::ShowModal(ModalType::PurgeTopicForm(
                    PurgeTopicFormState::new(topic_name.clone())
                )))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn make_key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
    }

    #[test]
    fn backspace_removes_a_unicode_character() {
        use crate::app::state::InputAction;

        let mut state = AppState::default();
        state.ui_state.active_modal = Some(ModalType::Input {
            title: "Filter".into(),
            placeholder: String::new(),
            value: "café".into(),
            action: InputAction::FilterTopics,
        });
        let key = make_key_event(KeyCode::Backspace, KeyModifiers::NONE);
        assert!(matches!(EventHandler::handle_key_event(key, &state),
            Some(Action::UpdateModalInput(value)) if value == "caf"));
    }

    #[test]
    fn tab_switches_details_unless_sidebar_is_focused() {
        let mut state = AppState {
            active_screen: Screen::TopicDetails { topic_name: "example".into() },
            ..Default::default()
        };
        let tab = make_key_event(KeyCode::Tab, KeyModifiers::NONE);
        assert!(matches!(EventHandler::handle_key_event(tab, &state), Some(Action::SwitchTopicDetailTab)));
        state.active_screen = Screen::ConsumerGroupDetails { group_id: "example".into() };
        assert!(matches!(EventHandler::handle_key_event(tab, &state), Some(Action::SwitchConsumerGroupDetailTab)));
        state.ui_state.sidebar_focused = true;
        assert!(matches!(EventHandler::handle_key_event(tab, &state), Some(Action::FocusContent)));
    }

    #[test]
    fn test_quit_keys() {
        let state = AppState::default();

        // Ctrl+C should quit
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &state,
        );
        assert!(matches!(action, Some(Action::Quit)));

        // Ctrl+Q should quit
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::Char('q'), KeyModifiers::CONTROL),
            &state,
        );
        assert!(matches!(action, Some(Action::Quit)));
    }

    #[test]
    fn test_help_key() {
        let state = AppState::default();

        // ? should show help
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::Char('?'), KeyModifiers::NONE),
            &state,
        );
        assert!(matches!(action, Some(Action::ShowHelp)));
    }

    #[test]
    fn test_navigation_keys() {
        let state = AppState::default();

        // Tab should focus content
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::Tab, KeyModifiers::NONE),
            &state,
        );
        assert!(matches!(action, Some(Action::FocusContent)));

        // Shift+Tab should focus sidebar
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::BackTab, KeyModifiers::SHIFT),
            &state,
        );
        assert!(matches!(action, Some(Action::FocusSidebar)));

        // Esc should go back
        let action = EventHandler::handle_key_event(
            make_key_event(KeyCode::Esc, KeyModifiers::NONE),
            &state,
        );
        assert!(matches!(action, Some(Action::GoBack)));
    }
}
