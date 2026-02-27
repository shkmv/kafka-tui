//! Topic-related action handlers.

use crate::app::actions::{Action, Command};
use crate::app::state::{
    AppState, Level, ModalType, Screen, TopicDetailTab, TopicInfo, TopicSortField,
};

use super::super::update::toast;

/// Handle topic actions.
pub fn handle(state: &mut AppState, action: &Action) -> Option<Command> {
    handle_topic_list(state, action)
        .or_else(|| handle_topic_detail(state, action))
        .or_else(|| handle_topic_ops(state, action))
}

/// Handle topic list actions: fetch, filter, sort, create, delete.
fn handle_topic_list(state: &mut AppState, action: &Action) -> Option<Command> {
    match action {
        Action::FetchTopics => {
            state.topics_state.loading = true;
            Some(Command::FetchTopicList)
        }

        Action::TopicsFetched(topics) => {
            state.topics_state.topics = topics.clone();
            state.topics_state.loading = false;
            state.topics_state.selected_index = 0;
            Some(Command::None)
        }

        Action::TopicsFetchFailed(e) => {
            state.topics_state.loading = false;
            toast(state, &format!("Failed to fetch topics: {}", e), Level::Error);
            Some(Command::None)
        }

        Action::SelectTopic(index) => {
            if *index < state.topics_state.filtered_topics().len() {
                state.topics_state.selected_index = *index;
            }
            Some(Command::None)
        }

        Action::FilterTopics(filter) => {
            state.topics_state.filter = filter.clone();
            state.topics_state.selected_index = 0;
            Some(Command::None)
        }

        Action::ClearTopicFilter => {
            state.topics_state.filter.clear();
            state.topics_state.selected_index = 0;
            Some(Command::None)
        }

        Action::SortTopics(field) => {
            if state.topics_state.sort_by == *field {
                state.topics_state.sort_ascending = !state.topics_state.sort_ascending;
            } else {
                state.topics_state.sort_by = field.clone();
                state.topics_state.sort_ascending = true;
            }
            sort_topics(state);
            Some(Command::None)
        }

        Action::CreateTopic {
            name,
            partitions,
            replication_factor,
        } => Some(Command::CreateKafkaTopic {
            name: name.clone(),
            partitions: *partitions,
            replication_factor: *replication_factor,
        }),

        Action::TopicCreated {
            name,
            partitions,
            replication_factor,
        } => {
            state.ui_state.active_modal = None;
            state.topics_state.topics.push(TopicInfo {
                name: name.clone(),
                partition_count: *partitions,
                replication_factor: *replication_factor,
                message_count: Some(0),
                is_internal: false,
            });
            toast(state, &format!("Topic '{}' created", name), Level::Success);
            Some(Command::None)
        }

        Action::TopicCreateFailed(e) => {
            toast(state, &format!("Failed to create topic: {}", e), Level::Error);
            Some(Command::None)
        }

        Action::DeleteTopic(name) => Some(Command::DeleteKafkaTopic(name.clone())),

        Action::TopicDeleted(name) => {
            state.ui_state.active_modal = None;
            toast(state, &format!("Topic '{}' deleted", name), Level::Success);
            Some(Command::FetchTopicList)
        }

        Action::TopicDeleteFailed(e) => {
            toast(state, &format!("Delete failed: {}", e), Level::Error);
            Some(Command::None)
        }

        _ => None,
    }
}

/// Handle topic detail and messages view actions.
fn handle_topic_detail(state: &mut AppState, action: &Action) -> Option<Command> {
    match action {
        Action::RequestViewTopicDetails => {
            state
                .topics_state
                .selected_topic()
                .map(|topic| topic.name.clone())
                .map(|topic_name| {
                    state.push_screen();
                    state.topics_state.current_detail = None;
                    state.topics_state.detail_tab = TopicDetailTab::default();
                    state.active_screen = Screen::TopicDetails {
                        topic_name: topic_name.clone(),
                    };
                    Command::FetchTopicDetails(topic_name)
                })
                .or(Some(Command::None))
        }

        Action::ViewTopicDetails(name) => {
            state.push_screen();
            state.topics_state.current_detail = None;
            state.topics_state.detail_tab = TopicDetailTab::default();
            state.active_screen = Screen::TopicDetails {
                topic_name: name.clone(),
            };
            Some(Command::FetchTopicDetails(name.clone()))
        }

        Action::TopicDetailsFetched(detail) => {
            state.topics_state.current_detail = Some(detail.clone());
            Some(Command::None)
        }

        Action::TopicDetailsFetchFailed(e) => {
            toast(state, e, Level::Error);
            Some(Command::None)
        }

        Action::SwitchTopicDetailTab => {
            state.topics_state.detail_tab = match state.topics_state.detail_tab {
                TopicDetailTab::Partitions => TopicDetailTab::Config,
                TopicDetailTab::Config => TopicDetailTab::Partitions,
            };
            Some(Command::None)
        }

        Action::ViewTopicMessages(name) => {
            state.push_screen();
            state.messages_state.current_topic = Some(name.clone());
            state.messages_state.messages.clear();
            state.messages_state.selected_index = 0;
            state.active_screen = Screen::Messages {
                topic_name: name.clone(),
            };
            Some(Command::FetchMessages {
                topic: name.clone(),
                offset_mode: state.messages_state.offset_mode.clone(),
                partition: state.messages_state.partition_filter,
                limit: 100,
            })
        }

        _ => None,
    }
}

/// Handle topic management actions: partitions, config, purge, form updates.
fn handle_topic_ops(state: &mut AppState, action: &Action) -> Option<Command> {
    match action {
        Action::AddPartitions { topic, new_count } => Some(Command::AddTopicPartitions {
            topic: topic.clone(),
            new_count: *new_count,
        }),

        Action::PartitionsAdded(topic) => {
            state.ui_state.active_modal = None;
            toast(
                state,
                &format!("Partitions added to '{}'", topic),
                Level::Success,
            );
            Some(Command::FetchTopicDetails(topic.clone()))
        }

        Action::PartitionsAddFailed(e) => {
            toast(state, &format!("Add partitions failed: {}", e), Level::Error);
            Some(Command::None)
        }

        Action::AlterTopicConfig { topic, configs } => Some(Command::AlterKafkaTopicConfig {
            topic: topic.clone(),
            configs: configs.clone(),
        }),

        Action::TopicConfigAltered(topic) => {
            state.ui_state.active_modal = None;
            toast(
                state,
                &format!("Config updated for '{}'", topic),
                Level::Success,
            );
            Some(Command::FetchTopicDetails(topic.clone()))
        }

        Action::TopicConfigAlterFailed(e) => {
            toast(state, &format!("Alter config failed: {}", e), Level::Error);
            Some(Command::None)
        }

        Action::PurgeTopic {
            topic,
            before_offset,
        } => Some(Command::PurgeKafkaTopic {
            topic: topic.clone(),
            before_offset: *before_offset,
        }),

        Action::TopicPurged(topic) => {
            state.ui_state.active_modal = None;
            toast(
                state,
                &format!("Messages purged from '{}'", topic),
                Level::Success,
            );
            Some(Command::FetchTopicDetails(topic.clone()))
        }

        Action::TopicPurgeFailed(e) => {
            toast(state, &format!("Purge failed: {}", e), Level::Error);
            Some(Command::None)
        }

        Action::UpdateAddPartitionsForm(form) => {
            if let Some(ModalType::AddPartitionsForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        Action::UpdateAlterConfigForm(form) => {
            if let Some(ModalType::AlterConfigForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        Action::UpdatePurgeTopicForm(form) => {
            if let Some(ModalType::PurgeTopicForm(current)) = &mut state.ui_state.active_modal {
                *current = form.clone();
            }
            Some(Command::None)
        }

        _ => None,
    }
}

fn sort_topics(state: &mut AppState) {
    let asc = state.topics_state.sort_ascending;
    state.topics_state.topics.sort_by(|a, b| {
        let cmp = match state.topics_state.sort_by {
            TopicSortField::Name => a.name.cmp(&b.name),
            TopicSortField::Partitions => a.partition_count.cmp(&b.partition_count),
            TopicSortField::Replication => a.replication_factor.cmp(&b.replication_factor),
        };
        if asc {
            cmp
        } else {
            cmp.reverse()
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::Action;

    fn make_topic(name: &str, partitions: i32) -> TopicInfo {
        TopicInfo {
            name: name.to_string(),
            partition_count: partitions,
            replication_factor: 1,
            message_count: None,
            is_internal: false,
        }
    }

    fn state_with_topics() -> AppState {
        let mut state = AppState::default();
        state.topics_state.topics = vec![
            make_topic("charlie", 3),
            make_topic("alpha", 1),
            make_topic("bravo", 5),
        ];
        state
    }

    #[test]
    fn sort_by_name_ascending() {
        let mut state = state_with_topics();
        let action = Action::SortTopics(TopicSortField::Name);
        handle(&mut state, &action);
        let names: Vec<_> = state.topics_state.topics
            .iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "bravo", "charlie"]);
        assert!(state.topics_state.sort_ascending);
    }

    #[test]
    fn sort_same_field_toggles_descending() {
        let mut state = state_with_topics();
        state.topics_state.sort_by = TopicSortField::Name;
        state.topics_state.sort_ascending = true;
        let action = Action::SortTopics(TopicSortField::Name);
        handle(&mut state, &action);
        let names: Vec<_> = state.topics_state.topics
            .iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["charlie", "bravo", "alpha"]);
        assert!(!state.topics_state.sort_ascending);
    }

    #[test]
    fn sort_by_partitions() {
        let mut state = state_with_topics();
        let action = Action::SortTopics(TopicSortField::Partitions);
        handle(&mut state, &action);
        let counts: Vec<_> = state.topics_state.topics
            .iter().map(|t| t.partition_count).collect();
        assert_eq!(counts, vec![1, 3, 5]);
    }

    #[test]
    fn filter_topics_resets_selection() {
        let mut state = state_with_topics();
        state.topics_state.selected_index = 2;
        let action = Action::FilterTopics("alpha".into());
        handle(&mut state, &action);
        assert_eq!(state.topics_state.filter, "alpha");
        assert_eq!(state.topics_state.selected_index, 0);
    }

    #[test]
    fn clear_topic_filter() {
        let mut state = state_with_topics();
        state.topics_state.filter = "test".into();
        state.topics_state.selected_index = 2;
        let action = Action::ClearTopicFilter;
        handle(&mut state, &action);
        assert!(state.topics_state.filter.is_empty());
        assert_eq!(state.topics_state.selected_index, 0);
    }

    #[test]
    fn topics_fetched_replaces_list() {
        let mut state = AppState::default();
        state.topics_state.loading = true;
        let topics = vec![make_topic("new", 1)];
        let action = Action::TopicsFetched(topics.clone());
        handle(&mut state, &action);
        assert!(!state.topics_state.loading);
        assert_eq!(state.topics_state.topics.len(), 1);
        assert_eq!(state.topics_state.selected_index, 0);
    }

    #[test]
    fn topic_created_adds_to_list() {
        let mut state = AppState::default();
        let action = Action::TopicCreated {
            name: "new-topic".into(),
            partitions: 3,
            replication_factor: 2,
        };
        handle(&mut state, &action);
        assert_eq!(state.topics_state.topics.len(), 1);
        assert_eq!(state.topics_state.topics[0].name, "new-topic");
        assert_eq!(state.topics_state.topics[0].partition_count, 3);
    }

    #[test]
    fn select_topic_within_bounds() {
        let mut state = state_with_topics();
        handle(&mut state, &Action::SelectTopic(1));
        assert_eq!(state.topics_state.selected_index, 1);
    }

    #[test]
    fn select_topic_out_of_bounds_ignored() {
        let mut state = state_with_topics();
        handle(&mut state, &Action::SelectTopic(100));
        assert_eq!(state.topics_state.selected_index, 0);
    }
}
