//! The Activities in Home Assistant: one select, "Activity", with "None" and every Activity the
//! board offers. Choosing one switches to it; "None" ends the one that runs.

use crate::application::activities::Activities;
use crate::application::settings::SettingsService;
use crate::mqtt::hub::{Hub, Note};
use rumqttc::QoS;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const NONE: &str = "None";
/// How often the list and the running Activity are compared with what was published.
const LOOK: Duration = Duration::from_secs(2);

/// `base`: the board's topic base; `node`: its Home Assistant device id.
pub async fn run(activities: Arc<Activities>, hub: Hub, settings: Arc<SettingsService>, base: String, node: String) {
    let (link, mut notes) = hub.join();
    let (state_topic, set_topic) = (format!("{base}/activity"), format!("{base}/activity/set"));
    let mut published: Option<(Vec<String>, String)> = None;
    let mut connected = false;
    loop {
        tokio::select! {
            note = notes.recv() => match note {
                None => return,
                Some(Note::Connected(_)) => {
                    connected = true;
                    published = None;
                    link.subscribe(set_topic.clone(), QoS::AtLeastOnce).await;
                }
                Some(Note::Lost(_)) | Some(Note::Off) => connected = false,
                Some(Note::Message { topic, payload, .. }) if topic == set_topic => {
                    let choice = String::from_utf8_lossy(&payload).trim().to_string();
                    choose(&activities, &choice).await;
                    published = None;
                }
                Some(Note::Message { .. }) => {}
            },
            _ = tokio::time::sleep(LOOK) => {}
        }
        if !connected {
            continue;
        }
        let now = shown(&activities);
        if published.as_ref().map(|(options, _)| options) != Some(&now.0) {
            let prefix = settings.get().mqtt.discovery_prefix.clone();
            let mut options = vec![NONE.to_string()];
            options.extend(now.0.iter().cloned());
            let config = json!({
                "unique_id": format!("{node}_activity"),
                "name": "Activity",
                "icon": "mdi:sofa",
                "options": options,
                "state_topic": state_topic,
                "command_topic": set_topic,
                "availability_topic": format!("{base}/availability"),
                "device": { "identifiers": [node] },
            });
            link.publish(format!("{prefix}/select/{node}/activity/config"), QoS::AtLeastOnce, true, config.to_string())
                .await;
        }
        if published.as_ref().map(|(_, running)| running) != Some(&now.1) {
            link.publish(state_topic.clone(), QoS::AtMostOnce, true, now.1.clone()).await;
        }
        published = Some(now);
    }
}

/// The names of the Activities, and the name of the one that runs ("None").
fn shown(activities: &Activities) -> (Vec<String>, String) {
    let list = activities.list();
    let running = list.iter().find(|(_, on)| *on).map(|(a, _)| a.name.clone()).unwrap_or_else(|| NONE.into());
    (list.into_iter().map(|(a, _)| a.name).collect(), running)
}

async fn choose(activities: &Activities, choice: &str) {
    let list = activities.list();
    if choice == NONE {
        for (a, _) in list.iter().filter(|(_, on)| *on) {
            let _ = activities.end(&a.id).await;
        }
    } else if let Some((a, _)) = list.iter().find(|(a, _)| a.name == choice) {
        if let Err(e) = activities.start(&a.id).await {
            log::warn!("Home Assistant: activity {}: {e:?}", a.id);
        }
    }
}
