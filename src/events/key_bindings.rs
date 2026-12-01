use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::actions::Action;
use crate::app::state::*;

pub fn global_key_binding(key: KeyEvent) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::CONTROL, KeyCode::Char('c' | 'q')) => Some(Action::Quit),
        (KeyModifiers::NONE, KeyCode::Char('q')) => Some(Action::Quit),
        (KeyModifiers::NONE, KeyCode::Char('?')) | (_, KeyCode::F(1)) => Some(Action::ShowHelp),
        (KeyModifiers::NONE, KeyCode::Tab) => Some(Action::FocusContent),
        (KeyModifiers::SHIFT, KeyCode::BackTab) => Some(Action::FocusSidebar),
        (KeyModifiers::NONE, KeyCode::Esc) => Some(Action::GoBack),
        (KeyModifiers::NONE, KeyCode::Char('1')) => {
            Some(Action::SelectSidebarItem(SidebarItem::Topics))
        }
        (KeyModifiers::NONE, KeyCode::Char('2')) => {
            Some(Action::SelectSidebarItem(SidebarItem::ConsumerGroups))
        }
        (KeyModifiers::NONE, KeyCode::Char('3')) => {
            Some(Action::SelectSidebarItem(SidebarItem::Brokers))
        }
        (KeyModifiers::NONE, KeyCode::Char('4')) => {
            Some(Action::SelectSidebarItem(SidebarItem::Logs))
        }
        _ => None,
    }
}

pub fn help_key_binding(key: KeyEvent) -> Option<Action> {
    matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q') | KeyCode::Enter)
        .then_some(Action::HideHelp)
}

pub fn modal_key_binding(key: KeyEvent, modal: &ModalType) -> Option<Action> {
    match modal {
        ModalType::Confirm { .. } => match key.code {
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => Some(Action::ModalConfirm),
            KeyCode::Esc | KeyCode::Char('n' | 'N') => Some(Action::ModalCancel),
            _ => None,
        },
        ModalType::Input { value, action, .. } => match key.code {
            KeyCode::Enter if matches!(action, InputAction::ConnectionPassword(_)) && value.is_empty() => None,
            KeyCode::Enter => Some(Action::ModalConfirm),
            KeyCode::Esc => Some(Action::ModalCancel),
            KeyCode::Char(c) => Some(Action::UpdateModalInput(format!("{}{}", value, c))),
            KeyCode::Backspace => {
                let mut value = value.clone();
                value.pop();
                Some(Action::UpdateModalInput(value))
            }
            _ => None,
        },
        ModalType::ConnectionForm(form) => connection_form_key(key, form),
        ModalType::TopicCreateForm(form) => topic_form_key(key, form),
        ModalType::ProduceForm(form) => produce_form_key(key, form),
        ModalType::AddPartitionsForm(form) => add_partitions_form_key(key, form),
        ModalType::AlterConfigForm(form) => alter_config_form_key(key, form),
        ModalType::PurgeTopicForm(form) => purge_topic_form_key(key, form),
    }
}

fn connection_form_key(key: KeyEvent, form: &ConnectionFormState) -> Option<Action> {
    let mut updated = form.clone();
    match key.code {
        KeyCode::Esc => return Some(Action::ModalCancel),
        KeyCode::Enter => {
            let ok = !form.name.is_empty() && !form.brokers.is_empty()
                && (!form.auth_type.requires_credentials()
                    || (!form.username.is_empty() && !form.password.is_empty()));
            return ok.then_some(Action::ModalConfirm);
        }
        KeyCode::Tab | KeyCode::Down => {
            updated.focused_field = conn_next(&form.focused_field, &form.auth_type);
        }
        KeyCode::BackTab | KeyCode::Up => {
            updated.focused_field = conn_prev(&form.focused_field, &form.auth_type);
        }
        KeyCode::Left if form.focused_field == ConnectionFormField::AuthType => {
            updated.auth_type = form.auth_type.prev();
            if !updated.auth_type.requires_credentials() {
                updated.username.clear();
                updated.password.clear();
            }
        }
        KeyCode::Right if form.focused_field == ConnectionFormField::AuthType => {
            updated.auth_type = form.auth_type.next();
            if !updated.auth_type.requires_credentials() {
                updated.username.clear();
                updated.password.clear();
            }
        }
        KeyCode::Char(c) => match form.focused_field {
            ConnectionFormField::Name => updated.name.push(c),
            ConnectionFormField::Brokers => updated.brokers.push(c),
            ConnectionFormField::ConsumerGroup => updated.consumer_group.push(c),
            ConnectionFormField::Username => updated.username.push(c),
            ConnectionFormField::Password => updated.password.push(c),
            _ => return None,
        },
        KeyCode::Backspace => match form.focused_field {
            ConnectionFormField::Name => { updated.name.pop(); }
            ConnectionFormField::Brokers => { updated.brokers.pop(); }
            ConnectionFormField::ConsumerGroup => { updated.consumer_group.pop(); }
            ConnectionFormField::Username => { updated.username.pop(); }
            ConnectionFormField::Password => { updated.password.pop(); }
            _ => return None,
        },
        _ => return None,
    }
    Some(Action::UpdateConnectionForm(updated))
}

fn conn_next(field: &ConnectionFormField, auth: &AuthType) -> ConnectionFormField {
    match field {
        ConnectionFormField::Name => ConnectionFormField::Brokers,
        ConnectionFormField::Brokers => ConnectionFormField::ConsumerGroup,
        ConnectionFormField::ConsumerGroup => ConnectionFormField::AuthType,
        ConnectionFormField::AuthType => {
            if auth.requires_credentials() {
                ConnectionFormField::Username
            } else {
                ConnectionFormField::Name
            }
        }
        ConnectionFormField::Username => ConnectionFormField::Password,
        ConnectionFormField::Password => ConnectionFormField::Name,
    }
}

fn conn_prev(field: &ConnectionFormField, auth: &AuthType) -> ConnectionFormField {
    match field {
        ConnectionFormField::Name => {
            if auth.requires_credentials() {
                ConnectionFormField::Password
            } else {
                ConnectionFormField::AuthType
            }
        }
        ConnectionFormField::Brokers => ConnectionFormField::Name,
        ConnectionFormField::ConsumerGroup => ConnectionFormField::Brokers,
        ConnectionFormField::AuthType => ConnectionFormField::ConsumerGroup,
        ConnectionFormField::Username => ConnectionFormField::AuthType,
        ConnectionFormField::Password => ConnectionFormField::Username,
    }
}

fn topic_form_key(key: KeyEvent, form: &TopicCreateFormState) -> Option<Action> {
    let mut updated = form.clone();
    match key.code {
        KeyCode::Esc => return Some(Action::ModalCancel),
        KeyCode::Enter => return (!form.name.is_empty()).then_some(Action::ModalConfirm),
        KeyCode::Tab | KeyCode::Down => updated.focused_field = match form.focused_field {
            TopicCreateFormField::Name => TopicCreateFormField::Partitions,
            TopicCreateFormField::Partitions => TopicCreateFormField::ReplicationFactor,
            TopicCreateFormField::ReplicationFactor => TopicCreateFormField::Name,
        },
        KeyCode::BackTab | KeyCode::Up => updated.focused_field = match form.focused_field {
            TopicCreateFormField::Name => TopicCreateFormField::ReplicationFactor,
            TopicCreateFormField::Partitions => TopicCreateFormField::Name,
            TopicCreateFormField::ReplicationFactor => TopicCreateFormField::Partitions,
        },
        KeyCode::Char(c) => match form.focused_field {
            TopicCreateFormField::Name => updated.name.push(c),
            TopicCreateFormField::Partitions if c.is_ascii_digit() => updated.partitions.push(c),
            TopicCreateFormField::ReplicationFactor if c.is_ascii_digit() => {
                updated.replication_factor.push(c);
            }
            _ => return None,
        },
        KeyCode::Backspace => match form.focused_field {
            TopicCreateFormField::Name => { updated.name.pop(); }
            TopicCreateFormField::Partitions => { updated.partitions.pop(); }
            TopicCreateFormField::ReplicationFactor => { updated.replication_factor.pop(); }
        },
        _ => return None,
    }
    Some(Action::UpdateTopicCreateForm(updated))
}

fn produce_form_key(key: KeyEvent, form: &ProduceFormState) -> Option<Action> {
    let mut updated = form.clone();
    match key.code {
        KeyCode::Esc => return Some(Action::ModalCancel),
        KeyCode::Enter => return (!form.value.is_empty()).then_some(Action::ModalConfirm),
        KeyCode::Tab | KeyCode::Down | KeyCode::Up | KeyCode::BackTab => {
            updated.focused_field = match form.focused_field {
                ProduceFormField::Key => ProduceFormField::Value,
                ProduceFormField::Value => ProduceFormField::Key,
            };
        }
        KeyCode::Char(c) => match form.focused_field {
            ProduceFormField::Key => updated.key.push(c),
            ProduceFormField::Value => updated.value.push(c),
        },
        KeyCode::Backspace => match form.focused_field {
            ProduceFormField::Key => { updated.key.pop(); }
            ProduceFormField::Value => { updated.value.pop(); }
        },
        _ => return None,
    }
    Some(Action::UpdateProduceForm(updated))
}

fn add_partitions_form_key(key: KeyEvent, form: &AddPartitionsFormState) -> Option<Action> {
    let mut updated = form.clone();
    match key.code {
        KeyCode::Esc => return Some(Action::ModalCancel),
        KeyCode::Enter => {
            let new_count: i32 = form.new_count.parse().unwrap_or(0);
            return (new_count > form.current_count).then_some(Action::ModalConfirm);
        }
        KeyCode::Char(c) if c.is_ascii_digit() => updated.new_count.push(c),
        KeyCode::Backspace => { updated.new_count.pop(); }
        _ => return None,
    }
    Some(Action::UpdateAddPartitionsForm(updated))
}

fn alter_config_form_key(key: KeyEvent, form: &AlterConfigFormState) -> Option<Action> {
    let mut updated = form.clone();

    if updated.editing {
        match key.code {
            KeyCode::Enter => {
                if let Some((_, val, modified)) = updated.configs.get_mut(updated.selected_index) {
                    *val = std::mem::take(&mut updated.edit_value);
                    *modified = true;
                }
                updated.editing = false;
            }
            KeyCode::Esc => { updated.editing = false; updated.edit_value.clear(); }
            KeyCode::Char(c) => updated.edit_value.push(c),
            KeyCode::Backspace => { updated.edit_value.pop(); }
            _ => return None,
        }
    } else {
        match key.code {
            KeyCode::Esc => return Some(Action::ModalCancel),
            KeyCode::Enter => {
                if updated.configs.iter().any(|(_, _, modified)| *modified) {
                    return Some(Action::ModalConfirm);
                }
                return None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                updated.selected_index = updated.selected_index.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if updated.selected_index + 1 < updated.configs.len() {
                    updated.selected_index += 1;
                }
            }
            KeyCode::Char('e') => {
                if let Some((_, val, _)) = updated.configs.get(updated.selected_index) {
                    updated.editing = true;
                    updated.edit_value = val.clone();
                }
            }
            _ => return None,
        }
    }
    Some(Action::UpdateAlterConfigForm(updated))
}

fn purge_topic_form_key(key: KeyEvent, form: &PurgeTopicFormState) -> Option<Action> {
    let mut updated = form.clone();
    match key.code {
        KeyCode::Esc => return Some(Action::ModalCancel),
        KeyCode::Enter => return Some(Action::ModalConfirm),
        KeyCode::Tab | KeyCode::Up | KeyCode::Down | KeyCode::Char(' ') => {
            updated.purge_all = !updated.purge_all;
        }
        KeyCode::Char(c) if !updated.purge_all && c.is_ascii_digit() => updated.offset.push(c),
        KeyCode::Backspace if !updated.purge_all => { updated.offset.pop(); }
        _ => return None,
    }
    Some(Action::UpdatePurgeTopicForm(updated))
}

pub fn screen_key_binding(screen: &Screen, key: KeyEvent, sidebar_focused: bool) -> Option<Action> {
    if sidebar_focused {
        return match key.code {
            KeyCode::Up | KeyCode::Char('k') => Some(Action::MoveUp),
            KeyCode::Down | KeyCode::Char('j') => Some(Action::MoveDown),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => Some(Action::Select),
            _ => None,
        };
    }

    list_nav_key(key).or_else(|| screen_specific_key(screen, key))
}

fn list_nav_key(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => Some(Action::MoveUp),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::MoveDown),
        KeyCode::PageUp => Some(Action::PageUp),
        KeyCode::PageDown => Some(Action::PageDown),
        KeyCode::Home | KeyCode::Char('g') => Some(Action::ScrollToTop),
        KeyCode::End | KeyCode::Char('G') => Some(Action::ScrollToBottom),
        _ => None,
    }
}

fn screen_specific_key(screen: &Screen, key: KeyEvent) -> Option<Action> {
    match screen {
        Screen::Welcome => welcome_key(key),
        Screen::Topics => topics_key(key),
        Screen::TopicDetails { topic_name } => topic_details_key(key, topic_name),
        Screen::Messages { topic_name } => messages_key(key, topic_name),
        Screen::ConsumerGroups => consumer_groups_key(key),
        Screen::ConsumerGroupDetails { group_id } => consumer_group_details_key(key, group_id),
        Screen::Brokers => brokers_key(key),
        Screen::Logs => logs_key(key),
    }
}

fn welcome_key(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Enter => Some(Action::Select),
        KeyCode::Char('n') => {
            Some(Action::ShowModal(ModalType::ConnectionForm(Default::default())))
        }
        KeyCode::Char('d') => Some(Action::RequestDeleteConnection),
        _ => None,
    }
}

fn topics_key(key: KeyEvent) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Enter | KeyCode::Char('m')) => Some(Action::Select),
        (KeyModifiers::NONE, KeyCode::Char('i')) => Some(Action::RequestViewTopicDetails),
        (KeyModifiers::NONE, KeyCode::Char('n')) => {
            Some(Action::ShowModal(ModalType::TopicCreateForm(Default::default())))
        }
        (KeyModifiers::NONE, KeyCode::Char('/')) => Some(Action::ShowModal(ModalType::Input {
            title: "Filter".into(),
            placeholder: "".into(),
            value: String::new(),
            action: InputAction::FilterTopics,
        })),
        (KeyModifiers::CONTROL, KeyCode::Char('l')) => Some(Action::ClearTopicFilter),
        (KeyModifiers::CONTROL, KeyCode::Char('r')) | (_, KeyCode::F(5)) => {
            Some(Action::FetchTopics)
        }
        _ => None,
    }
}

fn topic_details_key(key: KeyEvent, topic_name: &str) -> Option<Action> {
    match key.code {
        KeyCode::Tab | KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
            Some(Action::SwitchTopicDetailTab)
        }
        KeyCode::Char('m') => Some(Action::ViewTopicMessages(topic_name.to_string())),
        KeyCode::Char('d') => Some(Action::ShowModal(ModalType::Confirm {
            title: "Delete Topic".into(),
            message: format!("Delete '{}'?", topic_name),
            action: ConfirmAction::DeleteTopic(topic_name.to_string()),
        })),
        KeyCode::F(5) => Some(Action::ViewTopicDetails(topic_name.to_string())),
        _ => None,
    }
}

fn messages_key(key: KeyEvent, topic_name: &str) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Char('v') | KeyCode::Enter) => {
            Some(Action::ToggleMessageDetail)
        }
        (KeyModifiers::NONE, KeyCode::Char('p')) => {
            Some(Action::ShowModal(ModalType::ProduceForm(ProduceFormState {
                topic: topic_name.to_string(),
                ..Default::default()
            })))
        }
        (KeyModifiers::CONTROL, KeyCode::Char('r')) | (_, KeyCode::F(5)) => {
            Some(Action::FetchMessages {
                topic: topic_name.to_string(),
                offset_mode: OffsetMode::Latest,
                partition: None,
            })
        }
        (KeyModifiers::CONTROL, KeyCode::Char('l')) => Some(Action::ClearMessages),
        _ => None,
    }
}

fn consumer_groups_key(key: KeyEvent) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Enter) => Some(Action::Select),
        (KeyModifiers::NONE, KeyCode::Char('/')) => Some(Action::ShowModal(ModalType::Input {
            title: "Filter".into(),
            placeholder: "".into(),
            value: String::new(),
            action: InputAction::FilterConsumerGroups,
        })),
        (KeyModifiers::CONTROL, KeyCode::Char('l')) => Some(Action::ClearConsumerGroupFilter),
        (KeyModifiers::CONTROL, KeyCode::Char('r')) | (_, KeyCode::F(5)) => {
            Some(Action::FetchConsumerGroups)
        }
        _ => None,
    }
}

fn consumer_group_details_key(key: KeyEvent, group_id: &str) -> Option<Action> {
    match key.code {
        KeyCode::Tab | KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
            Some(Action::SwitchConsumerGroupDetailTab)
        }
        KeyCode::F(5) => Some(Action::ViewConsumerGroupDetails(group_id.to_string())),
        _ => None,
    }
}

fn brokers_key(key: KeyEvent) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::CONTROL, KeyCode::Char('r')) | (_, KeyCode::F(5)) => {
            Some(Action::FetchBrokers)
        }
        _ => None,
    }
}

fn logs_key(key: KeyEvent) -> Option<Action> {
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Char('c')) => Some(Action::ClearLogs),
        (KeyModifiers::NONE, KeyCode::Char('f') | KeyCode::Char('/')) => {
            Some(Action::CycleLogFilter)
        }
        _ => None,
    }
}

pub fn get_help_text(screen: &Screen) -> Vec<(&'static str, &'static str)> {
    let mut help_items = vec![
        ("q", "Quit"), ("?", "Help"), ("Tab", "Switch"), ("Esc", "Back"),
    ];
    help_items.extend(match screen {
        Screen::Welcome => vec![("Enter", "Connect"), ("n", "New"), ("d", "Delete")],
        Screen::Topics => vec![
            ("j/k", "Nav"), ("m", "Messages"), ("i", "Details"),
            ("n", "New"), ("/", "Filter"),
        ],
        Screen::Messages { .. } => vec![
            ("j/k", "Nav"), ("v", "Detail"), ("p", "Produce"), ("F5", "Refresh"),
        ],
        Screen::ConsumerGroups => vec![
            ("j/k", "Nav"), ("Enter", "Details"), ("/", "Filter"), ("F5", "Refresh"),
        ],
        Screen::TopicDetails { .. } => vec![
            ("Tab", "Switch"), ("m", "Messages"), ("d", "Delete"),
            ("p", "Add Parts"), ("e", "Config"), ("x", "Purge"),
        ],
        Screen::ConsumerGroupDetails { .. } => vec![("Tab", "Switch"), ("F5", "Refresh")],
        Screen::Brokers => vec![("F5", "Refresh")],
        Screen::Logs => vec![("j/k", "Nav"), ("c", "Clear"), ("f", "Filter")],
    });
    help_items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    // --- connection form ---

    #[test]
    fn connection_form_tab_moves_focus() {
        let form = ConnectionFormState::default();
        let result = connection_form_key(key(KeyCode::Tab), &form);
        match result {
            Some(Action::UpdateConnectionForm(updated)) => {
                assert_eq!(
                    updated.focused_field,
                    ConnectionFormField::Brokers,
                );
            }
            _ => panic!("expected UpdateConnectionForm"),
        }
    }

    #[test]
    fn connection_form_char_updates_name() {
        let form = ConnectionFormState {
            focused_field: ConnectionFormField::Name,
            name: "te".into(),
            ..Default::default()
        };
        let result = connection_form_key(key(KeyCode::Char('s')), &form);
        match result {
            Some(Action::UpdateConnectionForm(updated)) => {
                assert_eq!(updated.name, "tes");
            }
            _ => panic!("expected UpdateConnectionForm"),
        }
    }

    #[test]
    fn connection_form_backspace_deletes() {
        let form = ConnectionFormState {
            focused_field: ConnectionFormField::Name,
            name: "ab".into(),
            ..Default::default()
        };
        let result = connection_form_key(
            key(KeyCode::Backspace), &form,
        );
        match result {
            Some(Action::UpdateConnectionForm(updated)) => {
                assert_eq!(updated.name, "a");
            }
            _ => panic!("expected UpdateConnectionForm"),
        }
    }

    #[test]
    fn connection_form_enter_requires_fields() {
        let form = ConnectionFormState::default();
        let result = connection_form_key(key(KeyCode::Enter), &form);
        assert!(result.is_none());
    }

    #[test]
    fn connection_form_enter_valid() {
        let form = ConnectionFormState {
            name: "test".into(),
            brokers: "localhost:9092".into(),
            ..Default::default()
        };
        let result = connection_form_key(key(KeyCode::Enter), &form);
        assert!(matches!(result, Some(Action::ModalConfirm)));
    }

    // --- topic form ---

    #[test]
    fn topic_form_enter_requires_name() {
        let form = TopicCreateFormState::default();
        let result = topic_form_key(key(KeyCode::Enter), &form);
        assert!(result.is_none());
    }

    #[test]
    fn topic_form_digit_in_partitions() {
        let form = TopicCreateFormState {
            focused_field: TopicCreateFormField::Partitions,
            partitions: "1".into(),
            ..Default::default()
        };
        let result = topic_form_key(key(KeyCode::Char('2')), &form);
        match result {
            Some(Action::UpdateTopicCreateForm(updated)) => {
                assert_eq!(updated.partitions, "12");
            }
            _ => panic!("expected UpdateTopicCreateForm"),
        }
    }

    #[test]
    fn topic_form_rejects_non_digit() {
        let form = TopicCreateFormState {
            focused_field: TopicCreateFormField::Partitions,
            ..Default::default()
        };
        let result = topic_form_key(key(KeyCode::Char('a')), &form);
        assert!(result.is_none());
    }

    // --- screen key bindings ---

    #[test]
    fn topics_screen_slash_opens_filter() {
        let result = screen_specific_key(
            &Screen::Topics, key(KeyCode::Char('/')),
        );
        assert!(matches!(
            result,
            Some(Action::ShowModal(ModalType::Input { .. }))
        ));
    }

    #[test]
    fn topics_screen_n_opens_create_form() {
        let result = screen_specific_key(
            &Screen::Topics, key(KeyCode::Char('n')),
        );
        assert!(matches!(
            result,
            Some(Action::ShowModal(ModalType::TopicCreateForm(_)))
        ));
    }

    #[test]
    fn messages_screen_v_toggles_detail() {
        let result = screen_specific_key(
            &Screen::Messages { topic_name: "t".into() },
            key(KeyCode::Char('v')),
        );
        assert!(matches!(result, Some(Action::ToggleMessageDetail)));
    }

    #[test]
    fn sidebar_up_returns_move_up() {
        let result = screen_key_binding(
            &Screen::Topics, key(KeyCode::Up), true,
        );
        assert!(matches!(result, Some(Action::MoveUp)));
    }

    #[test]
    fn list_nav_page_up() {
        let result = list_nav_key(key(KeyCode::PageUp));
        assert!(matches!(result, Some(Action::PageUp)));
    }

    #[test]
    fn list_nav_home() {
        let result = list_nav_key(key(KeyCode::Home));
        assert!(matches!(result, Some(Action::ScrollToTop)));
    }

    #[test]
    fn global_ctrl_c_quits() {
        let result = global_key_binding(ctrl('c'));
        assert!(matches!(result, Some(Action::Quit)));
    }

    #[test]
    fn global_question_mark_shows_help() {
        let result = global_key_binding(key(KeyCode::Char('?')));
        assert!(matches!(result, Some(Action::ShowHelp)));
    }
}
