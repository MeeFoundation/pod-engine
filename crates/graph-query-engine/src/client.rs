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

/// The runs of each client's materialization of each partition.
pub(crate) type Runs = Mutex<HashMap<(String, String), Arc<Run>>>;

/// One client's materialization of one partition: one run at a time, and the calls that wait
/// share the next one.
#[derive(Default)]
pub(crate) struct Run {
    /// Held through a run; the last one that finished.
    done: tokio::sync::Mutex<Option<Done>>,
    queue: Mutex<Queue>,
}

struct Done {
    number: u64,
    registration: u64,
    result: Result<Report, String>,
}

/// The runs started, and the events no finished run has had.
#[derive(Default)]
struct Queue {
    started: u64,
    events: Vec<Event>,
}

impl Run {
    /// The result of a run that starts after this call: one of its own, or the one another call
    /// started while this one waited.
    async fn after(
        &self,
        materializer: &dyn Materializer,
        client: &Client,
        registration: u64,
        partition: &str,
        events: Vec<Event>,
    ) -> Result<Report, String> {
        let next = {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.events.extend(events);
            queue.started + 1
        };
        let mut done = self.done.lock().await;
        if let Some(done) = done.as_ref() {
            if done.number >= next && done.registration == registration {
                return done.result.clone();
            }
        }
        // Left in the queue until the run finishes: a run dropped half way passes them on.
        let (number, taken, events) = {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.started += 1;
            let mut events: Vec<Event> = Vec::new();
            for event in &queue.events {
                if !events.contains(event) {
                    events.push(event.clone());
                }
            }
            (queue.started, queue.events.len(), events)
        };
        let result = materializer.materialize(client, partition, &events).await;
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .events
            .drain(..taken);
        *done = Some(Done {
            number,
            registration,
            result: result.clone(),
        });
        result
    }
}

/// A client of the graph: it reads through handles held to its grant, and writes and announces
/// only there, into the zones of its own name (`info`, and `info:subjects`).
#[derive(Clone)]
pub struct Client {
    graph: Arc<Graph>,
    name: String,
    /// The one partition it is limited to, where it works inside one.
    within: Option<String>,
    /// For the client a materialization is given: the registration it was made for.
    registration: Option<u64>,
}

impl Client {
    pub(crate) fn new(graph: Arc<Graph>, name: String) -> Self {
        Self {
            graph,
            name,
            within: None,
            registration: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The partitions it reaches now: those granted, or the one it is limited to while that
    /// one is granted.
    pub fn granted(&self) -> Vec<String> {
        let mut granted = self.graph.granted(&self.name);
        if let Some(within) = &self.within {
            granted.retain(|p| p == within);
        }
        granted
    }

    /// This client limited to one of its partitions: it reads, writes and announces in that one
    /// alone, and reaches no other again.
    ///
    /// # Errors
    ///
    /// Where the client does not reach the partition.
    pub fn within(self, partition: impl Into<String>) -> GraphResult<Self> {
        let partition = partition.into();
        self.permit_partition(&partition)?;
        Ok(Self {
            within: Some(partition),
            ..self
        })
    }

    /// A handle on every partition the client reaches when each query runs.
    pub fn handle(&self) -> Handle {
        let within = self.within.clone().map(|p| vec![p]);
        Handle::granted(Arc::clone(&self.graph), self.name.clone(), within)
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

    /// Asked with the write gate held: a grant taken back, or a registration left, while a write
    /// waited for the gate refuses it.
    pub(crate) fn admit(&self, partition: &str) -> GraphResult<()> {
        self.permit_partition(partition)?;
        if self
            .registration
            .is_some_and(|r| r != self.graph.departures(&self.name))
        {
            return Err(GraphError::UnregisteredClient(self.name.clone()));
        }
        Ok(())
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
        self.graph.write_held(Some(self), kind, writes)
    }

    /// [`Graph::remove`].
    ///
    /// # Errors
    ///
    /// As [`Client::write`].
    pub fn remove(&self, kind: &str, partition: &str, key: &str) -> GraphResult<Report> {
        self.permit(kind, partition)?;
        self.graph.remove_held(Some(self), kind, partition, key)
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
    /// Where an event names a partition not granted, or this is the client a materialization was
    /// given, which delivers nothing; nothing is called then.
    pub async fn deliver(&self, events: &[Event]) -> GraphResult<Vec<Delivery>> {
        if self.registration.is_some() {
            return Err(GraphError::DeliveryInMaterialization(self.name.clone()));
        }
        for event in events {
            self.permit_partition(&event.partition)?;
        }
        Ok(self.graph.deliver(events).await)
    }
}

impl Graph {
    /// Grant the client `name` these partitions, in place of any it had. Grants live as long as
    /// the graph is open: a graph opened again grants nothing until the application does. It waits
    /// for a write under way, so none lands in a partition taken back once this returns.
    pub fn grant<I, P>(&self, name: &str, partitions: I)
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let mut granted: Vec<String> = partitions.into_iter().map(Into::into).collect();
        granted.sort();
        granted.dedup();
        let _writing = self.hold_writes();
        self.grants
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), granted);
    }

    /// Take back every partition of the client `name`; handles it made read nothing more, and no
    /// write of the client's lands once this returns.
    pub fn revoke(&self, name: &str) {
        let _writing = self.hold_writes();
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
    /// events name and its client is granted, with a client limited to that partition, one after
    /// another. One that fails does not stop the
    /// others. A call waits while the same client's materialization of the same partition runs,
    /// and the calls that wait share one run after it. A materialization delivers no event.
    pub async fn deliver(self: &Arc<Self>, events: &[Event]) -> Vec<Delivery> {
        let registered: Vec<(String, u64, Registered)> = {
            // No client leaves between reading a materialization and its registration.
            let _reading = self.hold_reads();
            self.materializers
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(kind, registered)| (kind.clone(), self.departures(kind), registered.clone()))
                .collect()
        };
        let mut partitions: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
        for event in events {
            partitions.entry(&event.partition).or_default().push(event);
        }
        let mut deliveries = Vec::new();
        for (kind, registration, (types, materializer)) in registered {
            let client = Client {
                registration: Some(registration),
                ..self.client(&kind)
            };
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
                let limited = Client {
                    within: Some((*partition).to_owned()),
                    ..client.clone()
                };
                let result = self
                    .run_of(&kind, partition)
                    .after(
                        materializer.as_ref(),
                        &limited,
                        registration,
                        partition,
                        events,
                    )
                    .await;
                deliveries.push(Delivery {
                    kind: kind.clone(),
                    partition: (*partition).to_owned(),
                    result,
                });
            }
        }
        deliveries
    }

    fn run_of(&self, kind: &str, partition: &str) -> Arc<Run> {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            runs.entry((kind.to_owned(), partition.to_owned()))
                .or_default(),
        )
    }
}
