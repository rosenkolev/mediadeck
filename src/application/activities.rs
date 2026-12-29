//! Starting, switching and ending Activities (ADR 0004) over the Device controls.

use crate::application::settings::SettingsService;
use crate::domain::activities::{self, Activity, Connection, Device, Setting, Step};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// What a Device control's work comes to: `Err` names what failed.
pub type Done<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// The Device controls (HDMI-CEC today), as the Activities use them.
pub trait DeviceControls: Send + Sync {
    /// The Devices on every Device control that runs, with their state.
    fn devices(&self) -> Vec<Device>;
    /// The Sessions `owner` holds now.
    fn sessions(&self, owner: &str) -> Vec<String>;
    /// Set `settings` in the Session `session` of `owner`, saving what was there.
    fn start<'a>(&'a self, owner: &'a str, session: &'a str, settings: &'a [Setting]) -> Done<'a>;
    /// End the Session; `restore` puts back what it changed.
    fn end<'a>(&'a self, owner: &'a str, session: &'a str, restore: bool) -> Done<'a>;
}

/// The owner of the Activities' Sessions, as other Session owners see it.
const OWNER: &str = "activities";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivityError {
    Unknown(String),
    /// Some fields could not be set or put back.
    Failed(String),
}

pub struct Activities {
    controls: Arc<dyn DeviceControls>,
    /// The user's own Activities and the cables they drew.
    settings: Arc<SettingsService>,
    /// One switch at a time.
    switching: tokio::sync::Mutex<()>,
}

impl Activities {
    pub fn new(controls: Arc<dyn DeviceControls>, settings: Arc<SettingsService>) -> Arc<Activities> {
        Arc::new(Activities { controls, settings, switching: tokio::sync::Mutex::new(()) })
    }

    /// The built-in Activities over the Devices found, then the user's own.
    fn all(&self) -> Vec<Activity> {
        let mut all = activities::builtin(&self.controls.devices());
        all.extend(self.settings.get().activities.own.iter().cloned());
        all
    }

    /// The user's own Activities, as saved.
    pub fn own(&self) -> Vec<Activity> {
        self.settings.get().activities.own.clone()
    }

    /// Replace the user's own Activities. The ones that can't run are dropped; their count is
    /// returned. Rules of removed Activities go with them.
    pub fn set_own(&self, list: Vec<Activity>) -> usize {
        let mut list = list;
        let dropped = activities::sanitize_own(&mut list);
        self.settings.update(|s| s.activities.own = list);
        dropped
    }

    pub fn rules(&self) -> Vec<crate::domain::rules::Rule> {
        self.settings.get().activities.rules.clone()
    }

    /// Replace the Rules; the ones that can't work are dropped, and counted.
    pub fn set_rules(&self, rules: Vec<crate::domain::rules::Rule>) -> usize {
        let before = rules.len();
        self.settings.update(|s| s.activities.rules = rules);
        before - self.settings.get().activities.rules.len()
    }

    /// Replace the Connections the user drew; the ones that make no sense are dropped, and counted.
    pub fn set_drawn(&self, connections: Vec<Connection>) -> usize {
        let mut list = connections;
        let dropped = activities::sanitize_drawn(&mut list);
        self.settings.update(|s| s.activities.connections = list);
        dropped
    }

    pub fn devices(&self) -> Vec<Device> {
        self.controls.devices()
    }

    /// The HDMI Connections found, then the ones the user drew.
    pub fn connections(&self) -> Vec<Connection> {
        let mut list = activities::connections(&self.controls.devices());
        list.extend(self.settings.get().activities.connections.iter().cloned());
        list
    }

    /// The Activities there are, each with whether it runs.
    pub fn list(&self) -> Vec<(Activity, bool)> {
        let running = self.running_ids();
        let all = self.all();
        all.into_iter().map(|a| (a.clone(), running.contains(&a.id))).collect()
    }

    /// Switch to the Activity `id`: what it names is set, what the others changed is put back.
    pub async fn start(&self, id: &str) -> Result<(), ActivityError> {
        let _one = self.switching.lock().await;
        let all = self.all();
        let to = all.iter().find(|a| a.id == id).ok_or_else(|| ActivityError::Unknown(id.into()))?;
        let ids = self.running_ids();
        let running: Vec<Activity> = all.iter().filter(|a| ids.contains(&a.id)).cloned().collect();
        log::info!("activity \"{}\"", to.name);
        self.run(activities::switch(&running, to)).await
    }

    /// End the Activity `id`, putting back what it changed when it does that.
    pub async fn end(&self, id: &str) -> Result<(), ActivityError> {
        let _one = self.switching.lock().await;
        if !self.running_ids().iter().any(|r| r == id) {
            return Err(ActivityError::Unknown(id.into()));
        }
        let all = self.all();
        let restore = all.iter().find(|a| a.id == id).is_none_or(|a| a.restore_on_end);
        log::info!("activity {id} ends");
        self.run(vec![Step::End { activity: id.into(), restore }]).await
    }

    fn running_ids(&self) -> Vec<String> {
        let sessions = self.controls.sessions(OWNER);
        let mut ids: Vec<String> =
            sessions.iter().filter_map(|s| activities::activity_of(s)).map(String::from).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    async fn run(&self, steps: Vec<Step>) -> Result<(), ActivityError> {
        let mut failed = Vec::new();
        for step in steps {
            let done = match &step {
                Step::Start(a) => self.controls.start(OWNER, &activities::session_name(&a.id), &a.settings).await,
                Step::End { activity, restore } => {
                    self.controls.end(OWNER, &activities::session_name(activity), *restore).await
                }
            };
            if let Err(e) = done {
                log::warn!("activity: {e}");
                failed.push(e);
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ActivityError::Failed(failed.join("; ")))
        }
    }
}

/// Run the Rules: each Trigger starts or ends the Activities its Rules name. A Rule with a
/// delay waits, and the opposite event on the same player cancels it ("stopped for 5 minutes"
/// stays undone when the music plays again within them).
pub async fn follow_rules(triggers: Arc<crate::application::triggers::Triggers>, activities: Arc<Activities>) {
    use crate::domain::rules::{Event, Then};
    use tokio::sync::broadcast::error::RecvError;
    let mut events = triggers.subscribe();
    let mut waiting: Vec<(Event, String, tokio::task::AbortHandle)> = Vec::new();
    loop {
        let trigger = match events.recv().await {
            Ok(t) => t,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        waiting.retain(|(_, _, task)| !task.is_finished());
        if let Some(undone) = trigger.event.opposite() {
            waiting.retain(|(when, player, task)| {
                let cancel = *when == undone && (player.is_empty() || *player == trigger.player);
                if cancel {
                    task.abort();
                }
                !cancel
            });
        }
        for rule in activities.rules().into_iter().filter(|r| r.matches(&trigger)) {
            let activities = activities.clone();
            let delay = std::time::Duration::from_secs(rule.after_secs.into());
            log::info!("rule: {:?} on \"{}\" -> {:?} {}", rule.when, trigger.player, rule.then, rule.activity);
            let task = tokio::spawn(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let done = match rule.then {
                    Then::Start => activities.start(&rule.activity).await,
                    Then::End => activities.end(&rule.activity).await,
                };
                match done {
                    Ok(()) | Err(ActivityError::Unknown(_)) if rule.then == Then::End => {}
                    Ok(()) => {}
                    Err(e) => log::warn!("rule for {}: {e:?}", rule.activity),
                }
            });
            if rule.after_secs > 0 {
                waiting.push((rule.when, trigger.player.clone(), task.abort_handle()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::settings::in_memory;
    use crate::application::triggers::Triggers;
    use crate::domain::activities::{DeviceKind, Field, StateSource, ALL_OFF, MUSIC};
    use crate::domain::rules::{Event, Rule, Then, Trigger};
    use crate::domain::settings::Settings;
    use std::sync::Mutex;

    /// A TV that takes everything, and the calls it got.
    #[derive(Default)]
    struct Recorder {
        sessions: Mutex<Vec<String>>,
        calls: Mutex<Vec<String>>,
    }

    impl DeviceControls for Recorder {
        fn devices(&self) -> Vec<Device> {
            vec![Device {
                port: "hdmi0".into(),
                id: "tv".into(),
                name: "TV".into(),
                kind: DeviceKind::Tv,
                power: Some(true),
                state: StateSource::Reported,
                address: Some(0),
            }]
        }

        fn sessions(&self, _owner: &str) -> Vec<String> {
            self.sessions.lock().unwrap().clone()
        }

        fn start<'a>(&'a self, _owner: &'a str, session: &'a str, _settings: &'a [Setting]) -> Done<'a> {
            self.calls.lock().unwrap().push(format!("start {session}"));
            let mut sessions = self.sessions.lock().unwrap();
            if !sessions.iter().any(|s| s == session) {
                sessions.push(session.into());
            }
            Box::pin(async { Ok(()) })
        }

        fn end<'a>(&'a self, _owner: &'a str, session: &'a str, restore: bool) -> Done<'a> {
            self.calls.lock().unwrap().push(format!("end {session} {restore}"));
            self.sessions.lock().unwrap().retain(|s| s != session);
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn switching_starts_one_and_ends_the_other() {
        let recorder = Arc::new(Recorder::default());
        let activities = Activities::new(recorder.clone(), in_memory(Settings::default()));
        activities.start(MUSIC).await.unwrap();
        activities.start(ALL_OFF).await.unwrap();
        assert_eq!(
            *recorder.calls.lock().unwrap(),
            ["start activity_music", "start activity_all_off", "end activity_music true"]
        );
        let running: Vec<_> = activities.list().into_iter().filter(|(_, on)| *on).map(|(a, _)| a.id).collect();
        assert_eq!(running, [ALL_OFF]);
        activities.end(ALL_OFF).await.unwrap();
        assert_eq!(recorder.calls.lock().unwrap().last().unwrap(), "end activity_all_off false", "all off stays off");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_unknown_activity_is_refused() {
        let activities = Activities::new(Arc::new(Recorder::default()), in_memory(Settings::default()));
        assert_eq!(activities.start("party").await, Err(ActivityError::Unknown("party".into())));
        assert_eq!(activities.end(MUSIC).await, Err(ActivityError::Unknown(MUSIC.into())));
    }

    fn own(id: &str) -> Activity {
        let setting = Setting { port: "hdmi0".into(), device: "tv".into(), field: Field::Power, value: "on".into() };
        Activity { id: id.into(), name: "Movie".into(), settings: vec![setting], restore_on_end: true }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn own_activities_run_like_built_in_ones() {
        let recorder = Arc::new(Recorder::default());
        let activities = Activities::new(recorder.clone(), in_memory(Settings::default()));
        assert_eq!(activities.set_own(vec![own("movie"), own("music")]), 1, "a built-in id is refused");
        activities.start("movie").await.unwrap();
        assert_eq!(recorder.calls.lock().unwrap().last().unwrap(), "start activity_movie");
        let names: Vec<_> = activities.list().into_iter().map(|(a, _)| a.id).collect();
        assert_eq!(names, [MUSIC, ALL_OFF, "movie"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn removing_an_activity_removes_its_rules() {
        let activities = Activities::new(Arc::new(Recorder::default()), in_memory(Settings::default()));
        activities.set_own(vec![own("movie")]);
        let rule = |activity: &str| Rule { activity: activity.into(), ..Default::default() };
        assert_eq!(activities.set_rules(vec![rule("movie"), rule(MUSIC), rule("party")]), 1);
        activities.set_own(Vec::new());
        assert_eq!(activities.rules(), [rule(MUSIC)]);
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_rule_starts_an_activity_and_the_opposite_event_cancels_a_waiting_one() {
        let recorder = Arc::new(Recorder::default());
        let activities = Activities::new(recorder.clone(), in_memory(Settings::default()));
        let start = Rule { when: Event::Playing, activity: MUSIC.into(), ..Default::default() };
        let end =
            Rule { when: Event::Stopped, then: Then::End, activity: MUSIC.into(), after_secs: 1, ..Default::default() };
        activities.set_rules(vec![start, end]);
        let triggers = Triggers::new();
        tokio::spawn(follow_rules(triggers.clone(), activities.clone()));
        settle().await;
        let trigger = |event| Trigger { event, player: "living".into(), ..Default::default() };

        triggers.publish(trigger(Event::Playing));
        settle().await;
        assert_eq!(recorder.sessions(OWNER), ["activity_music"]);
        triggers.publish(trigger(Event::Stopped));
        settle().await;
        triggers.publish(trigger(Event::Playing));
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        assert_eq!(recorder.sessions(OWNER), ["activity_music"], "playing again cancels the end");

        triggers.publish(trigger(Event::Stopped));
        tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
        assert!(recorder.sessions(OWNER).is_empty(), "stopped for a second ends Music");
    }
}
