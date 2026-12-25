//! A client's own way into the graph, held to the partitions the application granted it, and the
//! materializations the engine calls on the events it is given.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use crate::graph::{Graph, Handle};
use crate::materialize::{KeyState, KeyWrite, Report};
use crate::{GraphError, GraphResult};

/// Something changed in a partition: what, the event's type says; the engine reads nothing into it
/// and does not know where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub event_type: String,
    pub partition: String,
}

/// A materialization running: the report of what it wrote, or why it failed.
pub type Materializing<'a> = Pin<Box<dyn Future<Output = Result<Report, String>> + Send + 'a>>;

/// A client's code that writes its zones when an event it registered for arrives.
pub trait Materializer: Send + Sync {
    /// Brings `partition` of the client's zones in step, after `events`.
    fn materialize<'a>(
        &'a self,
        client: &'a Client,
        partition: &'a str,
        events: &'a [Event],
    ) -> Materializing<'a>;
}

/// What one materialization did with a delivery.
#[derive(Debug)]
pub struct Delivery {
    pub kind: String,
    pub partition: String,
    pub result: Result<Report, String>,
}

/// The event types a materialization is registered for, and the materialization.
pub(crate) type Registered = (Vec<String>, Arc<dyn Materializer>);

/// The lock each client's materialization of each partition runs under.
pub(crate) type Runs = Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>;

/// A client of the graph: it reads through handles held to its grant, and writes and announces
/// only there, into the zones of its own name (`info`, and `info:subjects`).
#[derive(Clone)]
pub struct Client {
    graph: Arc<Graph>,
    name: String,
}

impl Client {
    pub(crate) fn new(graph: Arc<Graph>, name: String) -> Self {
        Self { graph, name }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The partitions it is granted now.
    pub fn granted(&self) -> Vec<String> {
        self.graph.granted(&self.name)
    }

    /// A handle on every partition the client is granted when each query runs.
    pub fn handle(&self) -> Handle {
        Handle::granted(Arc::clone(&self.graph), self.name.clone(), None)
    }

    /// A handle on some of its partitions.
    ///
    /// # Errors
    ///
    /// Where one of them is not granted.
    pub fn handle_in<I, P>(&self, partitions: I) -> GraphResult<Handle>
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let partitions: Vec<String> = partitions.into_iter().map(Into::into).collect();
        for partition in &partitions {
            self.permit_partition(partition)?;
        }
        Ok(Handle::granted(
            Arc::clone(&self.graph),
            self.name.clone(),
            Some(partitions),
        ))
    }

    fn permit_partition(&self, partition: &str) -> GraphResult<()> {
        if self.granted().iter().any(|p| p == partition) {
            return Ok(());
        }
        Err(GraphError::NotGranted {
            client: self.name.clone(),
            partition: partition.to_owned(),
        })
    }

    fn permit(&self, kind: &str, partition: &str) -> GraphResult<()> {
        let own = kind
            .strip_prefix(&self.name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'));
        if !own {
            return Err(GraphError::NotItsZone {
                client: self.name.clone(),
                kind: kind.to_owned(),
            });
        }
        self.permit_partition(partition)
    }

    /// [`Graph::write`], in the client's zone of a partition it is granted.
    ///
    /// # Errors
    ///
    /// As [`Graph::write`], and where the zone or the partition is not the client's.
    pub fn write(&self, kind: &str, write: KeyWrite) -> GraphResult<Report> {
        self.write_many(kind, vec![write])
    }

    /// [`Graph::write_many`]; nothing is written where one write is refused.
    ///
    /// # Errors
    ///
    /// As [`Client::write`].
    pub fn write_many(&self, kind: &str, writes: Vec<KeyWrite>) -> GraphResult<Report> {
        for write in &writes {
            self.permit(kind, &write.partition)?;
        }
        self.graph.write_many(kind, writes)
    }

    /// [`Graph::remove`].
    ///
    /// # Errors
    ///
    /// As [`Client::write`].
    pub fn remove(&self, kind: &str, partition: &str, key: &str) -> GraphResult<Report> {
        self.permit(kind, partition)?;
        self.graph.remove(kind, partition, key)
    }

    /// [`Graph::keys`].
    ///
    /// # Errors
    ///
    /// As [`Client::write`].
    pub fn keys(&self, kind: &str, partition: &str) -> GraphResult<Vec<KeyState>> {
        self.permit(kind, partition)?;
        self.graph.keys(kind, partition)
    }

    /// Announce events of partitions the client is granted: the engine calls every
    /// materialization registered for them.
    ///
    /// # Errors
    ///
    /// Where an event names a partition not granted; nothing is called then.
    pub async fn deliver(&self, events: &[Event]) -> GraphResult<Vec<Delivery>> {
        for event in events {
            self.permit_partition(&event.partition)?;
        }
        Ok(self.graph.deliver(events).await)
    }
}

impl Graph {
    /// Grant the client `name` these partitions, in place of any it had. Grants live as long as
    /// the graph is open: a graph opened again grants nothing until the application does.
    pub fn grant<I, P>(&self, name: &str, partitions: I)
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let mut granted: Vec<String> = partitions.into_iter().map(Into::into).collect();
        granted.sort();
        granted.dedup();
        self.grants
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), granted);
    }

    /// Take back every partition of the client `name`; handles it made read nothing more.
    pub fn revoke(&self, name: &str) {
        self.grants
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
    }

    /// The partitions the client `name` is granted.
    pub fn granted(&self, name: &str) -> Vec<String> {
        self.grants
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    /// The client `name`'s way in, held to its grant.
    pub fn client(self: &Arc<Self>, name: &str) -> Client {
        Client::new(Arc::clone(self), name.to_owned())
    }

    /// Call `materializer` for events of `event_types` in the partitions the client `kind` is
    /// granted, in place of any it registered before.
    ///
    /// # Errors
    ///
    /// Where `kind` is not registered.
    pub fn register_materializer(
        &self,
        kind: &str,
        event_types: &[&str],
        materializer: Arc<dyn Materializer>,
    ) -> GraphResult<()> {
        if !self.ontologies().iter().any(|o| o.kind == kind) {
            return Err(GraphError::UnregisteredClient(kind.to_owned()));
        }
        let types = event_types.iter().map(|t| (*t).to_owned()).collect();
        self.materializers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(kind.to_owned(), (types, materializer));
        Ok(())
    }

    /// Call every materialization registered for the events' types, once for each partition those
    /// events name and its client is granted, one after another. One that fails does not stop the
    /// others. A call waits while the same client's materialization of the same partition runs, so
    /// a materialization delivers no event of its own partition.
    pub async fn deliver(self: &Arc<Self>, events: &[Event]) -> Vec<Delivery> {
        let registered: Vec<(String, Registered)> = self
            .materializers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(kind, registered)| (kind.clone(), registered.clone()))
            .collect();
        let mut partitions: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
        for event in events {
            partitions.entry(&event.partition).or_default().push(event);
        }
        let mut deliveries = Vec::new();
        for (kind, (types, materializer)) in registered {
            let client = self.client(&kind);
            let granted = client.granted();
            for (partition, events) in &partitions {
                if !granted.iter().any(|p| p == partition) {
                    continue;
                }
                let events: Vec<Event> = events
                    .iter()
                    .filter(|e| types.contains(&e.event_type))
                    .map(|e| (*e).clone())
                    .collect();
                if events.is_empty() {
                    continue;
                }
                let run = self.run_of(&kind, partition);
                let _running = run.lock().await;
                let result = materializer.materialize(&client, partition, &events).await;
                deliveries.push(Delivery {
                    kind: kind.clone(),
                    partition: (*partition).to_owned(),
                    result,
                });
            }
        }
        deliveries
    }

    fn run_of(&self, kind: &str, partition: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            runs.entry((kind.to_owned(), partition.to_owned()))
                .or_default(),
        )
    }
}
