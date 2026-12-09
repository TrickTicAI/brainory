//! Explicit operator metadata publication; never installs, activates or copies memory.
use std::path::Path;
use tricktic_memory::{
    db,
    memory::control_plane::cutover_roster::{Root, Roster},
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    // All errors are fixed labels: no private paths, JSON, SQL or credentials.
    run().await.map_err(|_| {
        anyhow::anyhow!("cutover roster operation failed; authority remains unavailable")
    })
}
async fn run() -> Result<(), ()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 1 && args.len() != 2 {
        return Err(());
    }
    let publish = args[0] == "publish";
    if !(publish && args.len() == 2 || args[0] == "inspect" && args.len() == 1) {
        return Err(());
    }
    let root_path = std::env::var_os("TRICKTIC_MEMORY_ROSTER_ROOT").ok_or(())?;
    let operator_uid: u32 = std::env::var("TRICKTIC_MEMORY_ROSTER_OPERATOR_UID")
        .map_err(|_| ())?
        .parse()
        .map_err(|_| ())?;
    let root_id = std::env::var("TRICKTIC_MEMORY_ROSTER_ROOT_ID")
        .map_err(|_| ())?
        .parse()
        .map_err(|_| ())?;
    let root = Root::open(Path::new(&root_path), operator_uid, root_id).map_err(|_| ())?;
    let manifest = if publish {
        Some(root.read_manifest(Path::new(&args[1])).map_err(|_| ())?)
    } else {
        None
    };
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL").map_err(|_| ())?;
    let pool = db::connect_url(&url).await.map_err(|_| ())?;
    let roster = Roster::new(pool.clone(), root);
    let value = match manifest {
        Some(manifest) => serde_json::to_value(roster.publish(&manifest).await.map_err(|_| ())?)
            .map_err(|_| ())?,
        None => serde_json::to_value(roster.inspect().await.map_err(|_| ())?).map_err(|_| ())?,
    };
    println!("{}", serde_json::to_string(&value).map_err(|_| ())?);
    pool.close().await;
    Ok(())
}
