//! Navigation action handlers.

use crate::app::actions::{Action, Command};
use crate::app::state::{AppState, InputAction, ModalType, Navigable, Screen};

/// Handle navigation actions.
pub fn handle(state: &mut AppState, action: &Action) -> Option<Command> {
    match action {
        Action::Navigate(screen) => {
            if &state.active_screen == screen {
                return Some(Command::None);
            }
            state.push_screen();
            state.active_screen = screen.clone();
            Some(fetch_screen(state, true))
        }

        Action::GoBack => {
            if state.ui_state.active_modal.take().is_some() {
                return Some(Command::None);
            }
            if std::mem::take(&mut state.ui_state.show_help) {
                return Some(Command::None);
            }
            if let Some(prev) = state.screen_history.pop() {
                state.active_screen = prev;
                return Some(fetch_screen(state, false));
            }
            Some(Command::None)
        }

        Action::FocusSidebar => {
            state.ui_state.sidebar_focused = true;
            Some(Command::None)
        }
        Action::FocusContent => {
            state.ui_state.sidebar_focused = false;
            Some(Command::None)
        }

        Action::SelectSidebarItem(item) => {
            state.ui_state.selected_sidebar_item = item.clone();
            handle(state, &Action::Navigate(item.to_screen()))
        }

        Action::MoveUp => {
            nav_up(state);
            Some(Command::None)
        }
        Action::MoveDown => {
            nav_down(state);
            Some(Command::None)
        }
        Action::MoveLeft => {
            if state.ui_state.sidebar_focused {
                sidebar_prev(state);
            }
            Some(Command::None)
        }
        Action::MoveRight => {
            if state.ui_state.sidebar_focused {
                sidebar_next(state);
            }
            Some(Command::None)
        }
        Action::PageUp => {
            for _ in 0..10 {
                nav_up(state);
            }
            Some(Command::None)
        }
        Action::PageDown => {
            for _ in 0..10 {
                nav_down(state);
            }
            Some(Command::None)
        }
        Action::ScrollToTop => {
            nav_to(state, 0);
            Some(Command::None)
        }
        Action::ScrollToBottom => {
            nav_to(state, usize::MAX);
            Some(Command::None)
        }
        Action::Select => Some(handle_select(state)),
        Action::Cancel => handle(state, &Action::GoBack),

        _ => None,
    }
}

fn nav_up(state: &mut AppState) {
    if state.ui_state.sidebar_focused {
        return sidebar_prev(state);
    }
    match &state.active_screen {
        Screen::Topics => state.topics_state.nav_up(),
        Screen::Messages { .. } => state.messages_state.nav_up(),
        Screen::ConsumerGroups => state.consumer_groups_state.nav_up(),
        Screen::Welcome => state.connection.nav_up(),
        Screen::Logs => state.logs_state.nav_up(),
        _ => {}
    }
}

fn nav_down(state: &mut AppState) {
    if state.ui_state.sidebar_focused {
        return sidebar_next(state);
    }
    match &state.active_screen {
        Screen::Topics => state.topics_state.nav_down(),
        Screen::Messages { .. } => state.messages_state.nav_down(),
        Screen::ConsumerGroups => state.consumer_groups_state.nav_down(),
        Screen::Welcome => state.connection.nav_down(),
        Screen::Logs => state.logs_state.nav_down(),
        _ => {}
    }
}

fn nav_to(state: &mut AppState, target: usize) {
    match &state.active_screen {
        Screen::Topics => state.topics_state.nav_to(target),
        Screen::Messages { .. } => state.messages_state.nav_to(target),
        Screen::ConsumerGroups => state.consumer_groups_state.nav_to(target),
        Screen::Logs => state.logs_state.nav_to(target),
        _ => {}
    }
}

fn sidebar_prev(state: &mut AppState) {
    state.ui_state.selected_sidebar_item = state.ui_state.selected_sidebar_item.prev();
}

fn sidebar_next(state: &mut AppState) {
    state.ui_state.selected_sidebar_item = state.ui_state.selected_sidebar_item.next();
}

fn handle_select(state: &mut AppState) -> Command {
    if state.ui_state.sidebar_focused {
        let item = state.ui_state.selected_sidebar_item.clone();
        state.ui_state.sidebar_focused = false;
        return handle(state, &Action::Navigate(item.to_screen())).unwrap_or(Command::None);
    }

    match &state.active_screen {
        Screen::Topics => {
            let screen = state.topics_state.selected_topic().map(|topic| Screen::Messages {
                topic_name: topic.name.clone(),
            });
            screen.and_then(|screen| handle(state, &Action::Navigate(screen))).unwrap_or(Command::None)
        }
        Screen::Messages { .. } => {
            state.messages_state.detail_expanded = !state.messages_state.detail_expanded;
            Command::None
        }
        Screen::ConsumerGroups => {
            let screen = state.consumer_groups_state.selected_group().map(|group| Screen::ConsumerGroupDetails {
                group_id: group.group_id.clone(),
            });
            screen.and_then(|screen| handle(state, &Action::Navigate(screen))).unwrap_or(Command::None)
        }
        Screen::Welcome => {
            let profile = state
                .connection
                .available_profiles
                .get(state.connection.selected_index)
                .cloned();
            profile
                .map(|mut profile| {
                    if profile.auth.password_mut().is_some() {
                        state.ui_state.active_modal = Some(ModalType::Input {
                            title: format!(" Password for {} ", profile.name),
                            placeholder: "Password".into(),
                            value: String::new(),
                            action: InputAction::ConnectionPassword(profile),
                        });
                        Command::None
                    } else {
                        super::connection::connect(state, profile)
                    }
                })
                .unwrap_or(Command::None)
        }
        _ => Command::None,
    }
}

fn fetch_screen(state: &mut AppState, refresh_lists: bool) -> Command {
    match &state.active_screen {
        Screen::Topics if refresh_lists => Command::FetchTopicList,
        Screen::ConsumerGroups if refresh_lists => Command::FetchConsumerGroupList,
        Screen::Brokers if refresh_lists => Command::FetchBrokerList,
        Screen::TopicDetails { topic_name } => {
            state.topics_state.current_detail = None;
            state.topics_state.detail_error = None;
            state.topics_state.detail_tab = Default::default();
            Command::FetchTopicDetails(topic_name.clone())
        }
        Screen::Messages { topic_name } => {
            state.messages_state.current_topic = Some(topic_name.clone());
            state.messages_state.messages.clear();
            state.messages_state.selected_index = 0;
            state.messages_state.loading = true;
            state.messages_state.warning = None;
            Command::FetchMessages {
                topic: topic_name.clone(),
                offset_mode: state.messages_state.offset_mode.clone(),
                partition: state.messages_state.partition_filter,
                limit: 100,
            }
        }
        Screen::ConsumerGroupDetails { group_id } => {
            state.consumer_groups_state.current_detail = None;
            state.consumer_groups_state.detail_error = None;
            state.consumer_groups_state.detail_tab = Default::default();
            Command::FetchConsumerGroupDetails(group_id.clone())
        }
        _ => Command::None,
    }
}
