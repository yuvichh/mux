//! The machines and the stores that were reached. The next thing that is
//! done in one of them needs no new connection, and nobody is asked for a
//! password twice.

#[cfg(any(feature = "ssh", feature = "cloud"))]
use tokio::sync::Mutex;

/// The machine `remote` is on.
#[cfg(feature = "ssh")]
pub(super) async fn machine(
    remote: &mux::Remote,
) -> Result<mux::ssh::Machine, mux::place::Failure> {
    type Reached = ((String, Option<u16>), mux::ssh::Machine);
    static REACHED: Mutex<Vec<Reached>> = Mutex::const_new(Vec::new());
    let named = (remote.host.clone(), remote.port);
    let mut reached = REACHED.lock().await;
    reached.retain(|(_, machine)| machine.is_connected());
    if let Some((_, machine)) = reached.iter().find(|(name, _)| *name == named) {
        return Ok(machine.clone());
    }
    let how = super::cp::how_to_reach();
    let machine = mux::ssh::Machine::reach(&remote.host, remote.port, &how).await?;
    reached.push((named, machine.clone()));
    Ok(machine)
}

#[cfg(feature = "cloud")]
static STORES: Mutex<Vec<(mux::Cloud, mux::cloud::Store)>> = Mutex::const_new(Vec::new());

/// The store `place` is in.
#[cfg(feature = "cloud")]
pub(super) async fn store(place: &mux::Cloud) -> Result<mux::cloud::Store, mux::place::Failure> {
    if let Some(store) = already(place).await {
        return Ok(store);
    }
    let store = mux::cloud::Store::reach(place).await?;
    STORES.lock().await.push((place.clone(), store.clone()));
    Ok(store)
}

/// The store `place` is in, if that was reached before to write to it.
#[cfg(feature = "cloud")]
pub(super) async fn already(place: &mux::Cloud) -> Option<mux::cloud::Store> {
    let stores = STORES.lock().await;
    let is_in_it =
        |other: &mux::Cloud| (&other.scheme, &other.bucket) == (&place.scheme, &place.bucket);
    let found = stores.iter().find(|(other, _)| is_in_it(other));
    found.map(|(_, store)| store.clone())
}
