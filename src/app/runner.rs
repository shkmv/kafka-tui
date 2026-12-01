use std::collections::{HashMap, VecDeque};
use std::mem::{discriminant, Discriminant};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event;
use ratatui::prelude::*;
use tokio::sync::mpsc;

use crate::app::actions::{Action, Command};
use crate::app::state::{AppState, Level, OffsetMode, Screen};
use crate::app::update::update;
use crate::events::handler::EventHandler;
use crate::kafka::config::KafkaConfig;
use crate::kafka::KafkaClient;
use crate::storage::connections;
use crate::ui::render::render_app;

pub struct App {
    state: AppState,
    tx: mpsc::UnboundedSender<Incoming>,
    rx: mpsc::UnboundedReceiver<Incoming>,
    client: Option<Arc<KafkaClient>>,
    reads: Reads,
}

/// Helper function to send an action and log if the channel is closed.
fn send_action(tx: &mpsc::UnboundedSender<Incoming>, action: Action) {
    if tx.send(Incoming::Action(action)).is_err() {
        tracing::warn!("Channel send failed - receiver dropped");
    }
}

impl App {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self { state: AppState::default(), tx, rx, client: None, reads: Reads::default() }
    }

    /// Send an action to the channel, logging if the send fails.
    fn send(&self, action: Action) {
        send_action(&self.tx, action);
    }

    pub async fn run<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        self.state.running = true;
        self.exec(Command::LoadConnectionProfiles).await;

        while self.state.running {
            terminal.draw(|f| render_app(f, &self.state))?;

            let cmd = if event::poll(Duration::from_millis(100))? {
                EventHandler::handle_event(event::read()?, &self.state)
                    .map(|action| self.apply_action(action))
                    .unwrap_or(Command::None)
            } else {
                update(&mut self.state, Action::Tick)
            };
            self.exec(cmd).await;

            while let Ok(incoming) = self.rx.try_recv() {
                let action = match incoming {
                    Incoming::Action(action) => action,
                    Incoming::Read(id, action) => {
                        if !self.reads.accept(id, &self.state.active_screen) {
                            continue;
                        }
                        action
                    }
                };
                let cmd = self.apply_action(action);
                self.exec(cmd).await;
            }
        }
        Ok(())
    }

    fn apply_action(&mut self, action: Action) -> Command {
        match &action {
            Action::ClearMessages => {
                self.reads.active.retain(|request, _| !matches!(request, ReadRequest::Messages { .. }));
            }
            Action::MessageProduced(name) => {
                self.reads.active.retain(|request, _| !matches!(
                    request, ReadRequest::Messages { topic, .. } if topic == name
                ));
            }
            Action::PartitionsAdded(name) | Action::TopicConfigAltered(name) | Action::TopicPurged(name) => {
                self.reads.active.remove(&ReadRequest::TopicDetails(name.clone()));
            }
            Action::TopicCreated { .. } | Action::TopicDeleted(_) => {
                self.reads.active.remove(&ReadRequest::Topics);
            }
            _ => {}
        }
        update(&mut self.state, action)
    }

    async fn exec(&mut self, cmd: Command) {
        let mut queue = VecDeque::new();
        queue.push_back(cmd);

        while let Some(cmd) = queue.pop_front() {
            self.exec_one(cmd, &mut queue).await;
        }
    }

    async fn exec_one(&mut self, cmd: Command, queue: &mut VecDeque<Command>) {
        match cmd {
            Command::None => {}
            Command::Batch(cmds) => {
                for cmd in cmds {
                    queue.push_back(cmd);
                }
            }

            Command::ConnectToKafka(profile) => {
                let config = KafkaConfig::from(profile);
                match KafkaClient::new(config).await {
                    Ok(c) => match c.test_connection().await {
                        Ok(_) => {
                            self.client = Some(c);
                            self.send(Action::ConnectionSuccess);
                        }
                        Err(e) => { self.send(Action::ConnectionFailed(e.to_string())); }
                    },
                    Err(e) => { self.send(Action::ConnectionFailed(e.to_string())); }
                }
            }

            Command::DisconnectFromKafka => {
                self.client = None;
                self.reads.active.clear();
            }

            Command::FetchTopicList => self.start_read(ReadRequest::Topics),
            Command::FetchTopicDetails(topic) => self.start_read(ReadRequest::TopicDetails(topic)),

            Command::CreateKafkaTopic { name, partitions, replication_factor } => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.create_topic(&name, partitions, replication_factor).await {
                        Ok(_) => send_action(
                            &tx,
                            Action::TopicCreated { name, partitions, replication_factor },
                        ),
                        Err(e) => send_action(&tx, Action::TopicCreateFailed(e.to_string())),
                    }
                });
            }

            Command::DeleteKafkaTopic(name) => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.delete_topic(&name).await {
                        Ok(_) => send_action(&tx, Action::TopicDeleted(name)),
                        Err(e) => send_action(&tx, Action::TopicDeleteFailed(e.to_string())),
                    }
                });
            }

            Command::FetchMessages { topic, offset_mode, partition, limit } => {
                self.start_read(ReadRequest::Messages { topic, offset_mode, partition, limit });
            }

            Command::ProduceKafkaMessage { topic, key, value, headers } => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.produce_message(&topic, key.as_deref(), &value, &headers).await {
                        Ok(_) => send_action(&tx, Action::MessageProduced(topic)),
                        Err(e) => send_action(&tx, Action::MessageProduceFailed(e.to_string())),
                    }
                });
            }

            Command::FetchConsumerGroupList => self.start_read(ReadRequest::Groups),
            Command::FetchConsumerGroupDetails(group) => self.start_read(ReadRequest::GroupDetails(group)),
            Command::FetchBrokerList => self.start_read(ReadRequest::Brokers),

            Command::LoadConnectionProfiles => {
                match connections::load_connections() {
                    Ok(p) => self.send(Action::ConnectionsLoaded(p)),
                    Err(e) => {
                        self.send(Action::ShowToast {
                            message: e.to_string(),
                            level: Level::Error,
                        });
                        self.send(Action::ConnectionsLoaded(vec![]));
                    }
                }
            }

            Command::SaveConnectionProfile(p) => {
                if let Err(e) = connections::save_connection(&p) {
                    self.send(Action::ShowToast { message: e.to_string(), level: Level::Error });
                }
            }

            Command::DeleteConnectionProfile(id) => {
                match connections::delete_connection(id) {
                    Ok(_) => self.send(Action::ConnectionDeleted(id)),
                    Err(e) => self.send(Action::ShowToast {
                        message: e.to_string(),
                        level: Level::Error,
                    }),
                }
            }

            Command::AddTopicPartitions { topic, new_count } => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.add_partitions(&topic, new_count).await {
                        Ok(_) => send_action(&tx, Action::PartitionsAdded(topic)),
                        Err(e) => send_action(&tx, Action::PartitionsAddFailed(e.to_string())),
                    }
                });
            }

            Command::AlterKafkaTopicConfig { topic, configs } => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.alter_topic_config(&topic, &configs).await {
                        Ok(_) => send_action(&tx, Action::TopicConfigAltered(topic)),
                        Err(e) => send_action(&tx, Action::TopicConfigAlterFailed(e.to_string())),
                    }
                });
            }

            Command::PurgeKafkaTopic { topic, before_offset } => {
                self.spawn_kafka(move |c, tx| async move {
                    match c.delete_records(&topic, before_offset).await {
                        Ok(_) => send_action(&tx, Action::TopicPurged(topic)),
                        Err(e) => send_action(&tx, Action::TopicPurgeFailed(e.to_string())),
                    }
                });
            }
        }
    }

    fn start_read(&mut self, request: ReadRequest) {
        if !request.matches(&self.state.active_screen) {
            return;
        }
        let Some(id) = self.reads.start(request.clone()) else { return };
        let tx = self.tx.clone();
        let Some(client) = self.client.clone() else {
            let _ = tx.send(Incoming::Read(id, request.failure("Not connected to Kafka".into())));
            return;
        };
        tokio::spawn(async move {
            let task_request = request.clone();
            let result = tokio::spawn(async move { task_request.run(&client).await }).await;
            let action = result.unwrap_or_else(|error| request.failure(error.to_string()));
            let _ = tx.send(Incoming::Read(id, action));
        });
    }

    fn spawn_kafka<F, Fut>(&self, f: F)
    where
        F: FnOnce(Arc<KafkaClient>, mpsc::UnboundedSender<Incoming>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        match &self.client {
            Some(c) => {
                let client = c.clone();
                let tx = self.tx.clone();
                let panic_tx = self.tx.clone();
                tokio::spawn(async move {
                    let result = tokio::spawn(async move {
                        f(client, tx).await;
                    })
                    .await;

                    if let Err(e) = result {
                        tracing::error!("Kafka task panicked: {}", e);
                        send_action(&panic_tx, Action::ShowToast {
                            message: format!("Internal error: {}", e),
                            level: Level::Error,
                        });
                    }
                });
            }
            None => {
                self.send(Action::ShowToast {
                    message: "Not connected to Kafka".into(),
                    level: Level::Error,
                });
            }
        }
    }
}

impl Default for App {
    fn default() -> Self { Self::new() }
}

enum Incoming {
    Action(Action),
    Read(u64, Action),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ReadRequest {
    Topics,
    TopicDetails(String),
    Groups,
    GroupDetails(String),
    Brokers,
    Messages { topic: String, offset_mode: OffsetMode, partition: Option<i32>, limit: usize },
}

impl ReadRequest {
    fn matches(&self, screen: &Screen) -> bool {
        match self {
            Self::TopicDetails(topic) => matches!(screen, Screen::TopicDetails { topic_name } if topic_name == topic),
            Self::Messages { topic, .. } => matches!(screen, Screen::Messages { topic_name } if topic_name == topic),
            Self::GroupDetails(group) => matches!(screen, Screen::ConsumerGroupDetails { group_id } if group_id == group),
            _ => true,
        }
    }

    async fn run(&self, client: &KafkaClient) -> Action {
        let result = match self {
            Self::Topics => client.list_topics().await.map(Action::TopicsFetched),
            Self::TopicDetails(topic) => client.get_topic_details(topic).await.map(Action::TopicDetailsFetched),
            Self::Groups => client.list_consumer_groups().await.map(Action::ConsumerGroupsFetched),
            Self::GroupDetails(group) => client.get_consumer_group_details(group).await.map(Action::ConsumerGroupDetailsFetched),
            Self::Brokers => client.list_brokers().await.map(|(brokers, cluster_id)| Action::BrokersFetched { brokers, cluster_id }),
            Self::Messages { topic, offset_mode, partition, limit } => {
                client.fetch_messages(topic, offset_mode.clone(), *partition, *limit).await.map(Action::MessagesFetched)
            }
        };
        result.unwrap_or_else(|error| self.failure(error.to_string()))
    }

    fn failure(&self, error: String) -> Action {
        match self {
            Self::Topics => Action::TopicsFetchFailed(error),
            Self::TopicDetails(_) => Action::TopicDetailsFetchFailed(error),
            Self::Groups => Action::ConsumerGroupsFetchFailed(error),
            Self::GroupDetails(_) => Action::ConsumerGroupDetailsFetchFailed(error),
            Self::Brokers => Action::BrokersFetchFailed(error),
            Self::Messages { .. } => Action::MessagesFetchFailed(error),
        }
    }
}

#[derive(Default)]
struct Reads {
    active: HashMap<ReadRequest, u64>,
    latest: HashMap<Discriminant<ReadRequest>, u64>,
    next_id: u64,
}

impl Reads {
    fn start(&mut self, request: ReadRequest) -> Option<u64> {
        let kind = discriminant(&request);
        if let Some(&id) = self.active.get(&request) {
            self.latest.insert(kind, id);
            return None;
        }
        self.next_id += 1;
        self.latest.insert(kind, self.next_id);
        self.active.insert(request, self.next_id);
        Some(self.next_id)
    }

    fn accept(&mut self, id: u64, screen: &Screen) -> bool {
        let Some(request) = self.active.iter().find_map(|(request, &current_id)| {
            (current_id == id).then(|| request.clone())
        }) else {
            return false;
        };
        self.active.remove(&request);
        self.latest.get(&discriminant(&request)) == Some(&id) && request.matches(screen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_and_back_navigation_keep_one_details_history_entry() {
        let mut state = AppState { active_screen: Screen::Topics, ..Default::default() };
        let topic = Action::ViewTopicDetails("sample".into());
        assert!(matches!(update(&mut state, topic.clone()), Command::FetchTopicDetails(_)));
        assert!(matches!(update(&mut state, topic), Command::FetchTopicDetails(_)));
        assert_eq!(state.screen_history, [Screen::Topics]);
        update(&mut state, Action::GoBack);
        assert_eq!(state.active_screen, Screen::Topics);
    }

    #[test]
    fn refresh_coalesces_and_late_reply_cannot_change_another_topic() {
        let mut reads = Reads::default();
        let first = ReadRequest::TopicDetails("first".into());
        let second = ReadRequest::TopicDetails("second".into());
        let screen = Screen::TopicDetails { topic_name: "second".into() };
        let first_id = reads.start(first).unwrap();
        let second_id = reads.start(second.clone()).unwrap();
        assert_eq!(reads.start(second), None);
        assert!(reads.accept(second_id, &screen));
        assert!(!reads.accept(first_id, &screen));
    }
}
