//! Every station's hub, made once at startup.
//!
//! A hub costs nothing while nobody listens to its station: no task, no connection, no
//! decoder, a few hundred bytes of bookkeeping. It opens its one upstream connection when
//! the first guild or browser asks for the station and closes it `hub::IDLE_GRACE` after
//! the last one left (see `hub`). Everything read from here for the website and `/acum`
//! (song titles, listener counts) is in memory: nothing here ever connects.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::hub::{Hub, HubEvent, Source};
use crate::station::Station;

/// One station and its hub.
pub struct Radio {
    pub station: &'static Station,
    pub hub: Arc<Hub>,
}

pub struct Radios {
    list: Vec<Radio>,
    default: usize,
}

impl Radios {
    /// A hub per station, each with its source (`make`); `default` is an index into
    /// `stations`. Returns each hub's event stream, by station index.
    pub fn new(
        stations: &'static [Station],
        default: usize,
        grace: Duration,
        make: impl Fn(&'static Station) -> Arc<dyn Source>,
    ) -> (Self, Vec<(usize, UnboundedReceiver<HubEvent>)>) {
        let mut list = Vec::with_capacity(stations.len());
        let mut events = Vec::with_capacity(stations.len());
        for (i, station) in stations.iter().enumerate() {
            let (hub, rx) = Hub::new(make(station), grace);
            list.push(Radio { station, hub });
            events.push((i, rx));
        }
        let default = default.min(list.len().saturating_sub(1));
        (Self { list, default }, events)
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Station `i` (index into `stations.txt` order). Panics on a bad index: indexes only
    /// come from [`Radios::find`] or [`Radios::default_index`].
    pub fn get(&self, i: usize) -> &Radio {
        &self.list[i]
    }

    /// Index of the station with this id.
    pub fn find(&self, id: &str) -> Option<usize> {
        self.list.iter().position(|r| r.station.id == id)
    }

    pub fn default_index(&self) -> usize {
        self.default
    }

    /// Browsers on `/live` over all stations.
    pub fn web_listeners(&self) -> usize {
        self.list.iter().map(|r| r.hub.web_listeners()).sum()
    }

    /// Stations with an open upstream connection right now.
    pub fn active(&self) -> usize {
        self.list.iter().filter(|r| r.hub.running()).count()
    }

    /// `/api/now`: `{"song": <default station's song>, "stations": {"<id>": "<song>" | null}}`.
    /// A station has a song only while somebody listens to it (its connection is open)
    /// and it sends a usable title. Read from memory; never opens a connection.
    pub fn now_body(&self) -> String {
        let stations: serde_json::Map<String, serde_json::Value> = self
            .list
            .iter()
            .map(|r| (r.station.id.clone(), r.hub.title().into()))
            .collect();
        serde_json::json!({
            "song": self.get(self.default).hub.title(),
            "stations": stations,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Sink;
    use serenity::async_trait;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Counts connections, per station.
    struct Counting(Arc<AtomicU32>);

    #[async_trait]
    impl Source for Counting {
        async fn run(&self, _mirror: usize, _sink: Sink) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
    }

    fn radios() -> (Radios, Vec<Arc<AtomicU32>>) {
        let stations = crate::station::all();
        let counters: Vec<Arc<AtomicU32>> = stations
            .iter()
            .map(|_| Arc::new(AtomicU32::new(0)))
            .collect();
        let c = counters.clone();
        let (radios, _events) = Radios::new(stations, 0, crate::hub::IDLE_GRACE, move |s| {
            let i = crate::station::find(&s.id).unwrap();
            Arc::new(Counting(c[i].clone())) as Arc<dyn Source>
        });
        (radios, counters)
    }

    fn connections(counters: &[Arc<AtomicU32>]) -> Vec<u32> {
        counters.iter().map(|c| c.load(Ordering::SeqCst)).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn only_listened_stations_connect_and_the_api_never_does() {
        let (radios, counters) = radios();
        assert_eq!(radios.len(), crate::station::all().len());
        // Nobody listens: no connection anywhere, whatever the API is asked.
        for _ in 0..100 {
            let v: serde_json::Value = serde_json::from_str(&radios.now_body()).unwrap();
            assert!(v["song"].is_null());
            assert_eq!(v["stations"].as_object().unwrap().len(), radios.len());
            assert!(v["stations"]["nebunya"].is_null());
            let _ = radios.web_listeners();
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(radios.active(), 0);
        assert!(connections(&counters).iter().all(|&c| c == 0));

        // A guild on Nebunya and a browser on Bubuiala: two connections, one each.
        let nebunya = radios.find("nebunya").unwrap();
        let bubuiala = radios.find("bubuiala").unwrap();
        let guild = radios.get(nebunya).hub.subscribe();
        let web = radios.get(bubuiala).hub.listen(10).unwrap();
        let second_guild = radios.get(nebunya).hub.subscribe();
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut want = vec![0u32; radios.len()];
        want[nebunya] = 1;
        want[bubuiala] = 1;
        assert_eq!(connections(&counters), want);
        assert_eq!(radios.active(), 2);
        assert_eq!(radios.web_listeners(), 1);

        // Everybody leaves: both close after the grace period; nothing reconnects.
        drop((guild, second_guild, web));
        tokio::time::sleep(crate::hub::IDLE_GRACE + Duration::from_secs(1)).await;
        assert_eq!(radios.active(), 0);
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(connections(&counters), want);
    }

    #[test]
    fn lookups() {
        let (radios, _) = radios();
        assert_eq!(radios.default_index(), 0);
        assert_eq!(radios.find("fm"), Some(radios.len() - 1));
        assert_eq!(radios.find("nu-exista"), None);
        assert_eq!(radios.get(1).station.id, "nebunya");
        assert_eq!(radios.len(), crate::station::all().len());
    }
}
