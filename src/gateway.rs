//! Discord gateway events → backend reports.
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use chrono::DateTime;
use serenity::{
    all::{
        Context, EventHandler, Guild, GuildId, GuildMemberUpdateEvent, Member, PartialGuild, Ready,
        Timestamp, UnavailableGuild, User, UserId,
    },
    async_trait,
    gateway::ConnectionStage,
    gateway::ShardStageUpdateEvent,
    http::Http,
};

use crate::{
    backend_client::{Backend, BackendClient, MemberReport, ServerReport},
    sync::{MemberSource, PAGE_SIZE, Syncer},
};

/// Lists members over Discord's REST API, which serenity rate-limits for us.
pub struct DiscordMembers {
    pub http: Arc<Http>,
}

impl MemberSource for DiscordMembers {
    async fn page(
        &self,
        guild_id: u64,
        after: Option<u64>,
    ) -> Result<Vec<(u64, MemberReport)>, String> {
        GuildId::new(guild_id)
            .members(&self.http, Some(PAGE_SIZE as u64), after.map(UserId::new))
            .await
            .map(|members| {
                members
                    .iter()
                    .map(|member| (member.user.id.get(), member_report(member)))
                    .collect()
            })
            .map_err(|error| error.to_string())
    }
}

/// Everything the gateway handler and the internal API share.
pub struct Shared {
    pub backend: Arc<BackendClient>,
    pub syncer: Syncer<DiscordMembers, BackendClient>,
    /// Servers the bot is in, as the gateway reported them.
    pub guilds: Mutex<HashSet<u64>>,
    /// True while the gateway session is connected.
    pub ready: AtomicBool,
}

impl Shared {
    pub fn knows(&self, guild_id: u64) -> bool {
        self.guilds
            .lock()
            .expect("guild set lock")
            .contains(&guild_id)
    }

    pub fn known_guilds(&self) -> Vec<u64> {
        self.guilds
            .lock()
            .expect("guild set lock")
            .iter()
            .copied()
            .collect()
    }
}

pub struct Handler {
    pub shared: Arc<Shared>,
}

fn timestamp(value: Timestamp) -> Option<DateTime<chrono::Utc>> {
    DateTime::from_timestamp(value.unix_timestamp(), 0)
}

fn user_fields(user: &User) -> (String, Option<String>, Option<String>, Option<String>, bool) {
    (
        user.id.get().to_string(),
        Some(user.name.clone()),
        user.global_name.clone(),
        user.avatar.map(|hash| hash.to_string()),
        user.bot,
    )
}

pub fn member_report(member: &Member) -> MemberReport {
    let (user_id, username, global_name, avatar, bot) = user_fields(&member.user);
    MemberReport {
        user_id,
        username,
        global_name,
        avatar,
        bot,
        nick: member.nick.clone(),
        guild_avatar: member.avatar.map(|hash| hash.to_string()),
        joined_at: member.joined_at.and_then(timestamp),
    }
}

fn update_report(event: &GuildMemberUpdateEvent) -> MemberReport {
    let (user_id, username, global_name, avatar, bot) = user_fields(&event.user);
    MemberReport {
        user_id,
        username,
        global_name,
        avatar,
        bot,
        nick: event.nick.clone(),
        guild_avatar: event.avatar.map(|hash| hash.to_string()),
        joined_at: timestamp(event.joined_at),
    }
}

impl Handler {
    async fn report_server(
        &self,
        guild_id: u64,
        name: String,
        icon: Option<String>,
        present: bool,
    ) {
        let report = ServerReport {
            name,
            icon,
            bot_present: present,
        };
        if let Err(error) = self.shared.backend.put_server(guild_id, &report).await {
            log::warn!("reporting server {guild_id}: {error}");
        }
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, _ctx: Context, ready: Ready) {
        log::info!(
            "connected as {} to {} servers",
            ready.user.name,
            ready.guilds.len()
        );
        self.shared.ready.store(true, Ordering::SeqCst);
    }

    async fn shard_stage_update(&self, _ctx: Context, event: ShardStageUpdateEvent) {
        let connected = matches!(event.new, ConnectionStage::Connected);
        self.shared.ready.store(connected, Ordering::SeqCst);
        if !connected {
            log::info!("gateway {:?}", event.new);
        }
    }

    /// Sent for every server on connect and whenever the bot joins one. Each triggers a full
    /// sync, which also repairs anything missed while disconnected.
    async fn guild_create(&self, _ctx: Context, guild: Guild, _is_new: Option<bool>) {
        let guild_id = guild.id.get();
        self.shared
            .guilds
            .lock()
            .expect("guild set lock")
            .insert(guild_id);
        self.report_server(
            guild_id,
            guild.name.clone(),
            guild.icon.map(|hash| hash.to_string()),
            true,
        )
        .await;
        self.shared.syncer.queue(guild_id);
    }

    async fn guild_update(&self, _ctx: Context, _old: Option<Guild>, new: PartialGuild) {
        self.report_server(
            new.id.get(),
            new.name.clone(),
            new.icon.map(|hash| hash.to_string()),
            true,
        )
        .await;
    }

    /// `unavailable` means a Discord outage, not removal: keep everything until it returns.
    async fn guild_delete(&self, _ctx: Context, incomplete: UnavailableGuild, full: Option<Guild>) {
        if incomplete.unavailable {
            return;
        }
        let guild_id = incomplete.id.get();
        self.shared
            .guilds
            .lock()
            .expect("guild set lock")
            .remove(&guild_id);
        let (name, icon) = full
            .map(|guild| (guild.name, guild.icon.map(|hash| hash.to_string())))
            .unwrap_or_default();
        self.report_server(guild_id, name, icon, false).await;
    }

    async fn guild_member_addition(&self, _ctx: Context, member: Member) {
        let guild_id = member.guild_id.get();
        if let Err(error) = self
            .shared
            .backend
            .put_member(guild_id, &member_report(&member))
            .await
        {
            log::warn!("reporting a join in {guild_id}: {error}");
        }
    }

    async fn guild_member_update(
        &self,
        _ctx: Context,
        _old: Option<Member>,
        _new: Option<Member>,
        event: GuildMemberUpdateEvent,
    ) {
        let guild_id = event.guild_id.get();
        if let Err(error) = self
            .shared
            .backend
            .put_member(guild_id, &update_report(&event))
            .await
        {
            log::warn!("reporting a member update in {guild_id}: {error}");
        }
    }

    async fn guild_member_removal(
        &self,
        _ctx: Context,
        guild_id: GuildId,
        user: User,
        _member: Option<Member>,
    ) {
        if let Err(error) = self
            .shared
            .backend
            .delete_member(guild_id.get(), user.id.get())
            .await
        {
            log::warn!("reporting a leave in {guild_id}: {error}");
        }
    }
}
