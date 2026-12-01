//! UI and modal action handlers.

use chrono::Utc;
use uuid::Uuid;

use crate::app::actions::{Action, Command};
use crate::app::state::{
    AppState, AuthConfig, AuthType, ConfirmAction, ConnectionProfile,
    InputAction, Level, ModalType, ToastMessage,
};
use crate::app::validation::{
    parse_new_partition_count, parse_offset, parse_partitions, parse_replication_factor,
};

/// Handle UI/modal actions.
pub fn handle(state: &mut AppState, action: &Action) -> Option<Command> {
    match action {
        Action::ShowHelp => {
            state.ui_state.show_help = true;
            Some(Command::None)
        }

        Action::HideHelp => {
            state.ui_state.show_help = false;
            Some(Command::None)
        }

        Action::ShowModal(modal) => {
            state.ui_state.active_modal = Some(modal.clone());
            Some(Command::None)
        }

        Action::HideModal => {
            state.ui_state.active_modal = None;
            Some(Command::None)
        }

        Action::ModalConfirm => Some(handle_modal_confirm(state)),

        Action::ModalCancel => {
            state.ui_state.active_modal = None;
            Some(Command::None)
        }

        Action::UpdateModalInput(new_value) => {
            if let Some(ModalType::Input { value, .. }) = &mut state.ui_state.active_modal {
                *value = new_value.clone();
            }
            Some(Command::None)
        }

        Action::UpdateConnectionForm(form) => {
            if let Some(ModalType::ConnectionForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        Action::UpdateTopicCreateForm(form) => {
            if let Some(ModalType::TopicCreateForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        Action::UpdateProduceForm(form) => {
            if let Some(ModalType::ProduceForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        Action::ShowToast { message, level } => {
            toast(state, message, *level);
            Some(Command::None)
        }

        Action::DismissToast(id) => {
            state.ui_state.toast_messages.retain(|t| t.id != *id);
            Some(Command::None)
        }

        _ => None,
    }
}

/// Add a toast message to the UI state and log it.
pub fn toast(state: &mut AppState, msg: &str, level: Level) {
    use crate::app::state::MAX_TOAST_MESSAGES;
    if state.ui_state.toast_messages.len() >= MAX_TOAST_MESSAGES {
        state.ui_state.toast_messages.remove(0);
    }
    state.ui_state.toast_messages.push(ToastMessage {
        id: Uuid::new_v4(),
        message: msg.into(),
        level,
        created_at: Utc::now(),
    });
    state.logs_state.add(level, msg.into());
}

/// Remove expired toast messages.
pub fn expire_toasts(toasts: &mut Vec<ToastMessage>) {
    let now = Utc::now();
    toasts.retain(|t| now.signed_duration_since(t.created_at) < chrono::Duration::seconds(5));
}

fn handle_modal_confirm(state: &mut AppState) -> Command {
    let Some(modal) = state.ui_state.active_modal.take() else {
        return Command::None;
    };
    match modal {
        ModalType::Confirm { action, .. } => confirm_action(action),
        ModalType::Input { action, value, .. } => confirm_input(state, action, value),
        ModalType::ConnectionForm(form) => confirm_connection(state, form),
        ModalType::TopicCreateForm(form) => confirm_topic_create(state, form),
        ModalType::ProduceForm(form) => confirm_produce(form),
        ModalType::AddPartitionsForm(form) => confirm_add_partitions(state, form),
        ModalType::AlterConfigForm(form) => confirm_alter_config(form),
        ModalType::PurgeTopicForm(form) => confirm_purge(state, form),
    }
}

fn confirm_action(action: ConfirmAction) -> Command {
    match action {
        ConfirmAction::DeleteTopic(name) => Command::DeleteKafkaTopic(name),
        ConfirmAction::DeleteConnection(id) => Command::DeleteConnectionProfile(id),
        ConfirmAction::DisconnectCluster => Command::DisconnectFromKafka,
        ConfirmAction::PurgeTopic { topic, before_offset } => {
            Command::PurgeKafkaTopic { topic, before_offset }
        }
    }
}

fn confirm_input(state: &mut AppState, action: InputAction, value: String) -> Command {
    match action {
        InputAction::FilterTopics => {
            state.topics_state.filter = value;
            state.topics_state.selected_index = 0;
            Command::None
        }
        InputAction::FilterConsumerGroups => {
            state.consumer_groups_state.filter = value;
            state.consumer_groups_state.selected_index = 0;
            Command::None
        }
        InputAction::ConnectionPassword(mut profile) => {
            if let Some(secret) = profile.auth.password_mut().filter(|_| !value.is_empty()) {
                *secret = value;
                super::connection::connect(state, profile)
            } else {
                Command::None
            }
        }
        InputAction::ProduceMessage { topic } => Command::ProduceKafkaMessage {
            topic,
            key: None,
            value,
            headers: Default::default(),
        },
        InputAction::CreateTopic => Command::CreateKafkaTopic {
            name: value,
            partitions: 1,
            replication_factor: 1,
        },
    }
}

fn confirm_connection(
    state: &mut AppState,
    form: crate::app::state::ConnectionFormState,
) -> Command {
    let auth = match form.auth_type {
        AuthType::None => AuthConfig::None,
        AuthType::SaslPlain => AuthConfig::SaslPlain {
            username: form.username,
            password: form.password,
        },
        AuthType::SaslScram256 => AuthConfig::SaslScram256 {
            username: form.username,
            password: form.password,
        },
        AuthType::SaslScram512 => AuthConfig::SaslScram512 {
            username: form.username,
            password: form.password,
        },
    };
    let consumer_group = if form.consumer_group.is_empty() {
        None
    } else {
        Some(form.consumer_group)
    };
    let profile = ConnectionProfile {
        id: Uuid::new_v4(),
        name: form.name,
        brokers: form.brokers,
        consumer_group,
        auth,
        created_at: Utc::now(),
        last_used: None,
    };
    super::connection::connect(state, profile)
}

fn confirm_topic_create(
    state: &mut AppState,
    form: crate::app::state::TopicCreateFormState,
) -> Command {
    match (
        parse_partitions(&form.partitions),
        parse_replication_factor(&form.replication_factor),
    ) {
        (Ok(partitions), Ok(replication_factor)) => Command::CreateKafkaTopic {
            name: form.name,
            partitions,
            replication_factor,
        },
        (Err(e), _) | (_, Err(e)) => {
            toast(state, &e.to_string(), Level::Error);
            state.ui_state.active_modal = Some(ModalType::TopicCreateForm(form));
            Command::None
        }
    }
}

fn confirm_produce(form: crate::app::state::ProduceFormState) -> Command {
    Command::ProduceKafkaMessage {
        topic: form.topic,
        key: if form.key.is_empty() { None } else { Some(form.key) },
        value: form.value,
        headers: Default::default(),
    }
}

fn confirm_add_partitions(
    state: &mut AppState,
    form: crate::app::state::AddPartitionsFormState,
) -> Command {
    match parse_new_partition_count(&form.new_count, form.current_count) {
        Ok(new_count) => Command::AddTopicPartitions {
            topic: form.topic,
            new_count,
        },
        Err(e) => {
            toast(state, &e.to_string(), Level::Error);
            state.ui_state.active_modal = Some(ModalType::AddPartitionsForm(form));
            Command::None
        }
    }
}

fn confirm_alter_config(form: crate::app::state::AlterConfigFormState) -> Command {
    let configs = form.modified_configs();
    if configs.is_empty() {
        Command::None
    } else {
        Command::AlterKafkaTopicConfig {
            topic: form.topic,
            configs,
        }
    }
}

fn confirm_purge(state: &mut AppState, form: crate::app::state::PurgeTopicFormState) -> Command {
    let before_offset = if form.purge_all {
        i64::MAX
    } else {
        match parse_offset(&form.offset) {
            Ok(offset) => offset,
            Err(e) => {
                toast(state, &e.to_string(), Level::Error);
                state.ui_state.active_modal = Some(ModalType::PurgeTopicForm(form));
                return Command::None;
            }
        }
    };
    let scope = if form.purge_all {
        "all records".into()
    } else {
        format!("records before offset {before_offset} in every partition")
    };
    state.ui_state.active_modal = Some(ModalType::Confirm {
        title: "Confirm purge".into(),
        message: format!("Permanently delete {scope} from '{}'?", form.topic),
        action: ConfirmAction::PurgeTopic { topic: form.topic, before_offset },
    });
    Command::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::state::{
        TopicCreateFormState, ProduceFormState, AddPartitionsFormState,
        PurgeTopicFormState, MAX_TOAST_MESSAGES,
    };

    #[test]
    fn toast_adds_message() {
        let mut state = AppState::default();
        toast(&mut state, "hello", Level::Info);
        assert_eq!(state.ui_state.toast_messages.len(), 1);
        assert_eq!(state.ui_state.toast_messages[0].message, "hello");
    }

    #[test]
    fn toast_respects_max() {
        let mut state = AppState::default();
        for i in 0..MAX_TOAST_MESSAGES + 5 {
            toast(&mut state, &format!("msg {}", i), Level::Info);
        }
        assert_eq!(
            state.ui_state.toast_messages.len(),
            MAX_TOAST_MESSAGES,
        );
    }

    #[test]
    fn toast_logs_to_logs_state() {
        let mut state = AppState::default();
        toast(&mut state, "logged", Level::Error);
        assert_eq!(state.logs_state.entries.len(), 1);
    }

    #[test]
    fn show_modal_sets_active_modal() {
        let mut state = AppState::default();
        let modal = ModalType::Confirm {
            title: "t".into(),
            message: "m".into(),
            action: ConfirmAction::DisconnectCluster,
        };
        let action = Action::ShowModal(modal);
        let result = handle(&mut state, &action);
        assert!(result.is_some());
        assert!(state.ui_state.active_modal.is_some());
    }

    #[test]
    fn hide_modal_clears_modal() {
        let mut state = AppState::default();
        state.ui_state.active_modal = Some(
            ModalType::Confirm {
                title: "t".into(),
                message: "m".into(),
                action: ConfirmAction::DisconnectCluster,
            },
        );
        handle(&mut state, &Action::HideModal);
        assert!(state.ui_state.active_modal.is_none());
    }

    #[test]
    fn confirm_topic_create_valid() {
        let mut state = AppState::default();
        state.ui_state.active_modal = Some(
            ModalType::TopicCreateForm(TopicCreateFormState {
                name: "test".into(),
                partitions: "3".into(),
                replication_factor: "1".into(),
                ..Default::default()
            }),
        );
        let cmd = handle_modal_confirm(&mut state);
        assert!(matches!(
            cmd,
            Command::CreateKafkaTopic { name, partitions: 3, replication_factor: 1 }
            if name == "test"
        ));
    }

    #[test]
    fn confirm_topic_create_invalid_partitions() {
        let mut state = AppState::default();
        state.ui_state.active_modal = Some(
            ModalType::TopicCreateForm(TopicCreateFormState {
                name: "test".into(),
                partitions: "0".into(),
                replication_factor: "1".into(),
                ..Default::default()
            }),
        );
        let cmd = handle_modal_confirm(&mut state);
        assert!(matches!(cmd, Command::None));
        assert!(state.ui_state.active_modal.is_some());
    }

    #[test]
    fn confirm_produce_with_key() {
        let form = ProduceFormState {
            topic: "t".into(),
            key: "k".into(),
            value: "v".into(),
            ..Default::default()
        };
        let cmd = confirm_produce(form);
        assert!(matches!(
            cmd,
            Command::ProduceKafkaMessage { topic, key: Some(k), value, .. }
            if topic == "t" && k == "k" && value == "v"
        ));
    }

    #[test]
    fn confirm_produce_empty_key_is_none() {
        let form = ProduceFormState {
            topic: "t".into(),
            key: "".into(),
            value: "v".into(),
            ..Default::default()
        };
        let cmd = confirm_produce(form);
        assert!(matches!(
            cmd,
            Command::ProduceKafkaMessage { key: None, .. }
        ));
    }

    #[test]
    fn confirm_add_partitions_valid() {
        let mut state = AppState::default();
        let form = AddPartitionsFormState {
            topic: "t".into(),
            new_count: "6".into(),
            current_count: 3,
        };
        let cmd = confirm_add_partitions(&mut state, form);
        assert!(matches!(
            cmd,
            Command::AddTopicPartitions { topic, new_count: 6 }
            if topic == "t"
        ));
    }

    #[test]
    fn confirm_add_partitions_invalid() {
        let mut state = AppState::default();
        let form = AddPartitionsFormState {
            topic: "t".into(),
            new_count: "2".into(),
            current_count: 3,
        };
        let cmd = confirm_add_partitions(&mut state, form);
        assert!(matches!(cmd, Command::None));
        assert!(state.ui_state.active_modal.is_some());
    }

    #[test]
    fn purge_requires_a_scope_and_a_second_confirmation() {
        let mut state = AppState::default();
        let form = PurgeTopicFormState::new("sample".into());
        assert!(!form.purge_all);
        assert!(matches!(confirm_purge(&mut state, form), Command::None));
        assert!(matches!(state.ui_state.active_modal, Some(ModalType::PurgeTopicForm(_))));
    }

    #[test]
    fn confirm_purge_all() {
        let mut state = AppState::default();
        let form = PurgeTopicFormState {
            topic: "t".into(),
            offset: String::new(),
            purge_all: true,
        };
        assert!(matches!(confirm_purge(&mut state, form), Command::None));
        let cmd = handle_modal_confirm(&mut state);
        assert!(matches!(
            cmd,
            Command::PurgeKafkaTopic { before_offset, .. }
            if before_offset == i64::MAX
        ));
    }

    #[test]
    fn confirm_purge_specific_offset() {
        let mut state = AppState::default();
        let form = PurgeTopicFormState {
            topic: "t".into(),
            offset: "100".into(),
            purge_all: false,
        };
        assert!(matches!(confirm_purge(&mut state, form), Command::None));
        let cmd = handle_modal_confirm(&mut state);
        assert!(matches!(
            cmd,
            Command::PurgeKafkaTopic { before_offset: 100, .. }
        ));
    }

    #[test]
    fn dismiss_toast_removes_by_id() {
        let mut state = AppState::default();
        toast(&mut state, "a", Level::Info);
        toast(&mut state, "b", Level::Info);
        let id = state.ui_state.toast_messages[0].id;
        handle(&mut state, &Action::DismissToast(id));
        assert_eq!(state.ui_state.toast_messages.len(), 1);
        assert_eq!(state.ui_state.toast_messages[0].message, "b");
    }
}
