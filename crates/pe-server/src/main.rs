use anyhow::Result;
use pe_agent::CancellationToken;
use pe_server::{App, Config};
#[tokio::main]
async fn main() -> Result<()> {
    let cfg = Config::from_env_args(std::env::args().skip(1))?;
    let listener = tokio::net::TcpListener::bind((cfg.host.as_str(), cfg.port)).await?;
    let app = App::open(cfg)?;
    println!("PE Workbench http://{}", listener.local_addr()?);
    let stop = CancellationToken::new();
    let signal = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    app.serve(listener, stop).await
}
