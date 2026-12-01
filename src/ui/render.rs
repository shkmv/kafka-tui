use ratatui::prelude::*;

use crate::app::state::{AppState, InputAction, ModalType, Screen};
use crate::ui::components::{
    AddPartitionsFormModal, AlterConfigFormModal, ConfirmModal, ConnectionFormModal,
    Header, HelpModal, InputModal, ProduceFormModal, PurgeTopicFormModal, Sidebar,
    StatusBar, Toast, TopicCreateFormModal,
};
use crate::ui::layout::{welcome_layout, AppLayout};
use crate::ui::screens::{
    brokers::BrokersScreen,
    consumer_groups::{ConsumerGroupDetailsScreen, ConsumerGroupsListScreen},
    logs::LogsScreen,
    messages::MessageBrowserScreen,
    topics::{TopicDetailsScreen, TopicsListScreen},
    welcome::WelcomeScreen,
};

pub fn render_app(frame: &mut Frame, state: &AppState) {
    match &state.active_screen {
        Screen::Welcome => render_welcome(frame, state),
        _ => render_main(frame, state),
    }
    render_overlays(frame, state);
}

fn render_welcome(frame: &mut Frame, state: &AppState) {
    let layout = welcome_layout(frame.area());
    Header::render(frame, layout.header, state);
    WelcomeScreen::render(frame, layout.content, state);
    StatusBar::render(frame, layout.status, state);
}

fn render_main(frame: &mut Frame, state: &AppState) {
    let layout = AppLayout::new(frame.area());
    Header::render(frame, layout.header, state);
    Sidebar::render(frame, layout.sidebar, state);
    render_content(frame, layout.content, state);
    StatusBar::render(frame, layout.status, state);
}

fn render_content(frame: &mut Frame, area: Rect, state: &AppState) {
    match &state.active_screen {
        Screen::Welcome => WelcomeScreen::render(frame, area, state),
        Screen::Topics => TopicsListScreen::render(frame, area, state),
        Screen::TopicDetails { topic_name } => {
            TopicDetailsScreen::render(frame, area, state, topic_name);
        }
        Screen::Messages { topic_name } => {
            MessageBrowserScreen::render(frame, area, state, topic_name);
        }
        Screen::ConsumerGroups => ConsumerGroupsListScreen::render(frame, area, state),
        Screen::ConsumerGroupDetails { group_id } => {
            ConsumerGroupDetailsScreen::render(frame, area, state, group_id);
        }
        Screen::Brokers => BrokersScreen::render(frame, area, state),
        Screen::Logs => LogsScreen::render(frame, area, state),
    }
}

fn render_overlays(frame: &mut Frame, state: &AppState) {
    if state.ui_state.show_help {
        HelpModal::render(frame, &state.active_screen);
        return;
    }

    if let Some(modal) = &state.ui_state.active_modal {
        match modal {
            ModalType::Confirm { title, message, .. } => {
                ConfirmModal::render(frame, title, message);
            }
            ModalType::Input { title, placeholder, value, action } => {
                if matches!(action, InputAction::ConnectionPassword(_)) {
                    InputModal::render(frame, title, placeholder, &"*".repeat(value.chars().count()));
                } else {
                    InputModal::render(frame, title, placeholder, value);
                }
            }
            ModalType::ConnectionForm(f) => ConnectionFormModal::render(frame, f),
            ModalType::TopicCreateForm(f) => TopicCreateFormModal::render(frame, f),
            ModalType::ProduceForm(f) => ProduceFormModal::render(frame, f),
            ModalType::AddPartitionsForm(f) => AddPartitionsFormModal::render(frame, f),
            ModalType::AlterConfigForm(f) => AlterConfigFormModal::render(frame, f),
            ModalType::PurgeTopicForm(f) => PurgeTopicFormModal::render(frame, f),
        }
    }

    Toast::render(frame, &state.ui_state.toast_messages);
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::state::{KafkaMessage, Level};

    #[test]
    fn failed_read_has_a_distinct_empty_state() {
        use crate::app::actions::Action;
        use crate::app::state::MessageBatch;

        let mut state = AppState {
            active_screen: Screen::Messages { topic_name: "example".into() },
            ..Default::default()
        };
        crate::app::update::update(&mut state, Action::MessagesFetched(MessageBatch {
            messages: Vec::new(),
            warning: Some("Topic authorization failed".into()),
        }));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| render_app(frame, &state)).unwrap();
        let screen: String = terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(screen.contains("Unable to read messages"));
        assert!(!screen.contains("No messages"));
    }

    #[test]
    fn unicode_message_and_toast_render_in_a_narrow_terminal() {
        let mut state = AppState {
            active_screen: Screen::Messages { topic_name: "example".into() },
            ..Default::default()
        };
        state.messages_state.messages.push(KafkaMessage {
            partition: 0,
            offset: 0,
            timestamp: None,
            key: Some("日本語のメッセージ".into()),
            value: "日本語のメッセージ".repeat(8),
            headers: Default::default(),
        });
        crate::app::update::toast(&mut state, "Saved", Level::Success);

        for width in [10, 100] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            terminal.draw(|frame| render_app(frame, &state)).unwrap();
        }
    }
}
