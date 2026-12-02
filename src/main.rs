use std::{
    collections::HashSet,
    sync::{Arc, Mutex, atomic::AtomicBool},
};

use actix_web::{App, HttpServer, middleware::Logger, web};
use serenity::{Client, all::GatewayIntents, http::Http};

mod backend_client;
mod config;
mod gateway;
mod internal_api;
mod sync;

use crate::{
    backend_client::BackendClient,
    config::Config,
    gateway::{DiscordMembers, Handler, Shared},
    internal_api::ApiState,
    sync::Syncer,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    // serenity logs every gateway span and heartbeat at info.
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,serenity=warn,tracing::span=warn"),
    )
    .init();

    let config = Config::from_env()?;
    log::info!("configuration loaded: {config:?}");

    let http = Arc::new(Http::new(&config.discord_bot_token));
    let backend = Arc::new(BackendClient::new(
        &config.backend_internal_url,
        &config.internal_api_token,
    ));
    let shared = Arc::new(Shared {
        syncer: Syncer::new(
            Arc::new(DiscordMembers { http: http.clone() }),
            backend.clone(),
        ),
        backend,
        guilds: Mutex::new(HashSet::new()),
        ready: AtomicBool::new(false),
    });

    // Members only: no message content, no presences.
    let intents = GatewayIntents::GUILDS | GatewayIntents::GUILD_MEMBERS;
    let mut client = Client::builder(&config.discord_bot_token, intents)
        .event_handler(Handler {
            shared: shared.clone(),
        })
        .await?;

    // Periodic full syncs repair anything a missed gateway event left behind.
    let periodic = shared.clone();
    let interval = config.full_sync_interval;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            for guild_id in periodic.known_guilds() {
                periodic.syncer.queue(guild_id);
            }
        }
    });

    let api_state = web::Data::new(ApiState {
        shared,
        token: config.internal_api_token.clone(),
    });
    log::info!("internal API on port {}", config.internal_port);
    let server = HttpServer::new(move || {
        App::new()
            .app_data(api_state.clone())
            .wrap(
                Logger::new(r#"%a "%r" %s %T"#)
                    .exclude("/healthz")
                    .exclude("/readyz"),
            )
            .configure(internal_api::configure)
    })
    .workers(1)
    .bind(("0.0.0.0", config.internal_port))?
    .run();

    tokio::select! {
        result = server => result?,
        result = client.start() => result?,
    }
    Ok(())
}
