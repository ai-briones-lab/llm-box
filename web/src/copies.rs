// SPDX-License-Identifier: GPL-3.0-or-later
//! Several copies of the box's model, one for each graphics card, and who goes to which. Each
//! copy is a model service of its own (`llm-box copies on`), and answers as fast as a box with
//! one card; together they answer that many conversations at once.
//!
//! A conversation stays with the copy that has it in memory: another one would first have to
//! read all of it again. It moves when its copy has no place free and another one has nothing
//! to do. The first copy is the box's main model service, on which the page chooses the model;
//! the others are kept on the same model here, and are given work only once they have it.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::net::TcpStream;

use crate::{boxmodel::BoxModel, llama};

const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// A copy that did not take a connection is left alone for this long.
const REST: Duration = Duration::from_secs(10);
/// A model that does not load (too large for that card) is tried again after this long.
const TRY_AGAIN: Duration = Duration::from_secs(120);
/// So many conversations are remembered with their copy.
const REMEMBERED: usize = 2000;

struct Copy {
    router: String,
    target: String,
    /// Answers being written now.
    busy: AtomicUsize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The model it has loaded, and how many answers it writes at a time.
    model: Option<String>,
    places: usize,
    away_until: Option<Instant>,
    /// When it was last told to load the model.
    told: Option<(String, Instant)>,
}

pub struct Copies {
    all: Vec<Copy>,
    homes: Mutex<HashMap<u64, (usize, Instant)>>,
}

/// One answer being written: its copy counts it until this is dropped.
pub struct Place {
    copies: Arc<Copies>,
    copy: usize,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.copies.all[self.copy]
            .busy
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// What tells one conversation from another in what the agent asks: how it begins (the
/// instructions and the first message), which stays the same while it goes on.
pub fn conversation(asked: &Value) -> u64 {
    let mut h = DefaultHasher::new();
    if let Some(messages) = asked["messages"].as_array() {
        for m in messages.iter().take(2) {
            m.to_string().hash(&mut h);
        }
    }
    h.finish()
}

impl Copies {
    pub fn new(router: &str, others: &[String]) -> io::Result<Arc<Self>> {
        let all = std::iter::once(router)
            .chain(others.iter().map(String::as_str))
            .map(|r| {
                Ok(Copy {
                    router: r.to_string(),
                    target: llama::host_port(r)?,
                    busy: AtomicUsize::new(0),
                    state: Mutex::new(State {
                        places: 1,
                        ..State::default()
                    }),
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Arc::new(Copies {
            all,
            homes: Mutex::default(),
        }))
    }

    /// Looks after the copies as long as the server runs. Nothing to do with one.
    pub fn keep(self: &Arc<Self>, model: Arc<BoxModel>) {
        if self.all.len() < 2 {
            return;
        }
        let copies = self.clone();
        tokio::spawn(async move {
            loop {
                copies.look(model.current().as_deref()).await;
                tokio::time::sleep(LOOK_AGAIN).await;
            }
        });
    }

    /// Learns what each copy has loaded, and loads the box's model where it is not.
    pub async fn look(&self, current: Option<&str>) {
        let one = async |i: usize, c: &Copy| {
            let models = llama::models(&c.router).await.unwrap_or_default();
            let loaded = models.iter().find(|m| m.loaded);
            {
                let mut s = c.state.lock().unwrap();
                s.model = loaded.map(|m| m.id.clone());
                s.places = loaded.map_or(1, |m| m.places);
            }
            let Some(wanted) = current else { return };
            let idle = models
                .iter()
                .any(|m| m.id == wanted && (m.status == "unloaded" || m.status == "failed"));
            // The first one is loaded by the page's choice, or by the first question.
            if i > 0 && idle && c.busy.load(Ordering::Relaxed) == 0 {
                {
                    let mut s = c.state.lock().unwrap();
                    if s.told
                        .as_ref()
                        .is_some_and(|(m, t)| m == wanted && t.elapsed() < TRY_AGAIN)
                    {
                        return;
                    }
                    s.told = Some((wanted.to_string(), Instant::now()));
                }
                let body = json!({"model": wanted});
                if let Err(e) = llama::post_json(&c.router, "/models/load", &body).await {
                    eprintln!("the copy at {}: loading {wanted}: {e}", c.router);
                }
            }
        };
        futures_util::future::join_all(self.all.iter().enumerate().map(|(i, c)| one(i, c))).await;
    }

    /// The copies that can answer now, the best first.
    fn order(&self, conversation: u64, model: &str) -> Vec<usize> {
        let now = Instant::now();
        let home = self
            .homes
            .lock()
            .unwrap()
            .get(&conversation)
            .map(|(i, _)| *i);
        let mut can: Vec<(usize, usize, usize)> = Vec::new();
        for (i, c) in self.all.iter().enumerate() {
            let s = c.state.lock().unwrap();
            let ready = i == 0 || s.model.as_deref() == Some(model);
            if ready && s.away_until.is_none_or(|t| t <= now) {
                can.push((i, c.busy.load(Ordering::Relaxed), s.places));
            }
        }
        can.sort_by_key(|(i, busy, _)| (*busy, *i));
        if let Some(at) = can.iter().position(|(i, ..)| Some(*i) == home) {
            let (_, busy, places) = can[at];
            let a_free_one = can[0].1 == 0;
            if busy < places || !a_free_one {
                let c = can.remove(at);
                can.insert(0, c);
            }
        }
        let mut order: Vec<usize> = can.into_iter().map(|(i, ..)| i).collect();
        if order.is_empty() {
            order.push(0);
        }
        order
    }

    /// Connects to the copy that is to answer this, and counts the answer there.
    pub async fn connect(
        self: &Arc<Self>,
        asked: Option<(u64, &str)>,
    ) -> io::Result<(TcpStream, Option<Place>)> {
        let Some((conversation, model)) = asked else {
            // The list of the models, the health: the main one's.
            return Ok((TcpStream::connect(&self.all[0].target).await?, None));
        };
        let mut last = io::Error::other("no model service");
        for i in self.order(conversation, model) {
            let c = &self.all[i];
            // Counted before it is connected: two that ask at once do not both see it free.
            c.busy.fetch_add(1, Ordering::Relaxed);
            let place = Place {
                copies: self.clone(),
                copy: i,
            };
            match TcpStream::connect(&c.target).await {
                Ok(s) => {
                    self.remember(conversation, i);
                    return Ok((s, Some(place)));
                }
                Err(e) => {
                    c.state.lock().unwrap().away_until = Some(Instant::now() + REST);
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn remember(&self, conversation: u64, copy: usize) {
        let mut homes = self.homes.lock().unwrap();
        homes.insert(conversation, (copy, Instant::now()));
        if homes.len() > REMEMBERED {
            let mut seen: Vec<Instant> = homes.values().map(|(_, t)| *t).collect();
            seen.sort();
            let half = seen[seen.len() / 2];
            homes.retain(|_, (_, t)| *t > half);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three(places: usize) -> Arc<Copies> {
        let c = Copies::new(
            "http://127.0.0.1:1",
            &["http://127.0.0.1:2".into(), "http://127.0.0.1:3".into()],
        )
        .unwrap();
        for one in &c.all {
            let mut s = one.state.lock().unwrap();
            (s.model, s.places) = (Some("m".into()), places);
        }
        c
    }

    fn busy(c: &Copies, n: [usize; 3]) {
        for (one, n) in c.all.iter().zip(n) {
            one.busy.store(n, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_new_conversation_goes_where_the_least_is_going_on() {
        let c = three(1);
        assert_eq!(c.order(7, "m"), [0, 1, 2]);
        busy(&c, [1, 0, 0]);
        assert_eq!(c.order(7, "m"), [1, 2, 0]);
        busy(&c, [2, 1, 1]);
        assert_eq!(c.order(7, "m")[0], 1);
    }

    #[test]
    fn one_that_goes_on_stays_unless_it_would_wait_beside_a_free_copy() {
        let c = three(1);
        c.remember(7, 2);
        assert_eq!(c.order(7, "m")[0], 2);
        busy(&c, [0, 0, 1]);
        assert_eq!(c.order(7, "m")[0], 0);
        busy(&c, [1, 1, 1]);
        assert_eq!(c.order(7, "m")[0], 2);
        // With places for four answers at a time, it does not wait.
        let c = three(4);
        c.remember(7, 2);
        busy(&c, [0, 0, 3]);
        assert_eq!(c.order(7, "m")[0], 2);
        busy(&c, [0, 0, 4]);
        assert_eq!(c.order(7, "m")[0], 0);
    }

    #[test]
    fn a_copy_with_another_model_or_out_of_reach_gets_nothing() {
        let c = three(1);
        c.all[1].state.lock().unwrap().model = Some("other".into());
        c.all[2].state.lock().unwrap().away_until = Some(Instant::now() + REST);
        assert_eq!(c.order(7, "m"), [0]);
        // The main one is asked in any case: it loads the model itself.
        c.all[0].state.lock().unwrap().away_until = Some(Instant::now() + REST);
        assert_eq!(c.order(7, "m"), [0]);
    }

    #[test]
    fn a_conversation_is_known_by_how_it_begins() {
        let talk = |more: &[&str]| {
            let mut m = vec![
                json!({"role": "system", "content": "s"}),
                json!({"role": "user", "content": "hello"}),
            ];
            m.extend(more.iter().map(|t| json!({"role": "user", "content": t})));
            conversation(&json!({"messages": m}))
        };
        assert_eq!(talk(&[]), talk(&["and", "then"]));
        assert_ne!(
            talk(&[]),
            conversation(
                &json!({"messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "bye"}]})
            )
        );
    }

    #[test]
    fn what_is_remembered_does_not_grow_without_end() {
        let c = three(1);
        for i in 0..5000 {
            c.remember(i, 1);
        }
        assert!(c.homes.lock().unwrap().len() <= REMEMBERED);
    }

    #[tokio::test]
    async fn a_copy_that_does_not_answer_is_passed_over() {
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = format!("http://{}", up.local_addr().unwrap());
        let c = Copies::new("http://127.0.0.1:1", &[up]).unwrap();
        c.all[1].state.lock().unwrap().model = Some("m".into());
        let (_, place) = c.connect(Some((7, "m"))).await.unwrap();
        let place = place.unwrap();
        assert_eq!(place.copy, 1);
        assert_eq!(c.all[1].busy.load(Ordering::Relaxed), 1);
        assert_eq!(c.all[0].busy.load(Ordering::Relaxed), 0);
        drop(place);
        assert_eq!(c.all[1].busy.load(Ordering::Relaxed), 0);
    }
}
