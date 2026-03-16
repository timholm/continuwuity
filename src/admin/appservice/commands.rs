use conduwuit::{Err, Result, checked};
use futures::{FutureExt, StreamExt, TryFutureExt};

use crate::admin_command;

#[admin_command]
pub(super) async fn register(&self) -> Result {
	let body = &self.body;
	let body_len = self.body.len();
	if body_len < 2
		|| !body[0].trim().starts_with("```")
		|| body.last().unwrap_or(&"").trim() != "```"
	{
		return Err!("Expected code block in command body. Add --help for details.");
	}

	let range = 1..checked!(body_len - 1)?;
	let appservice_config_body = body[range].join("\n");
	let parsed_config = serde_saphyr::from_str(&appservice_config_body);
	match parsed_config {
		| Err(e) => return Err!("Could not parse appservice config as YAML: {e}"),
		| Ok(registration) => match self
			.services
			.appservice
			.register_appservice(&registration, &appservice_config_body)
			.await
			.map(|()| registration.id)
		{
			| Err(e) => return Err!("Failed to register appservice: {e}"),
			| Ok(id) => write!(self, "Appservice registered with ID: {id}"),
		},
	}
	.await
}

#[admin_command]
pub(super) async fn unregister(&self, appservice_identifier: String) -> Result {
	match self
		.services
		.appservice
		.unregister_appservice(&appservice_identifier)
		.await
	{
		| Err(e) => return Err!("Failed to unregister appservice: {e}"),
		| Ok(()) => write!(self, "Appservice unregistered."),
	}
	.await
}

#[admin_command]
pub(super) async fn show_appservice_config(&self, appservice_identifier: String) -> Result {
	match self
		.services
		.appservice
		.get_registration(&appservice_identifier)
		.await
	{
		| None => return Err!("Appservice does not exist."),
		| Some(config) => {
			let config_str = serde_saphyr::to_string(&config)?;
			write!(self, "Config for {appservice_identifier}:\n\n```yaml\n{config_str}\n```")
		},
	}
	.await
}

#[admin_command]
pub(super) async fn list_registered(&self) -> Result {
	self.services
		.appservice
		.iter_ids()
		.collect()
		.map(Ok)
		.and_then(|appservices: Vec<_>| {
			let len = appservices.len();
			let list = appservices.join(", ");
			write!(self, "Appservices ({len}): {list}")
		})
		.await
}

#[admin_command]
pub(super) async fn clear_cache(&self) -> Result {
	self.services
		.rooms
		.state_cache
		.clear_appservice_in_room_cache();

	write!(self, "Appservice in-room cache cleared.").await
}

#[admin_command]
pub(super) async fn cache_stats(&self) -> Result {
	let (len, capacity) = self
		.services
		.rooms
		.state_cache
		.get_appservice_in_room_cache_usage();

	write!(
		self,
		"Appservice in-room cache: {len} entries, capacity {capacity}"
	)
	.await
}

#[admin_command]
pub(super) async fn list_rooms(&self, appservice_identifier: String) -> Result {
	let registrations = self.services.appservice.read().await;
	let appservice = registrations.get(&appservice_identifier);

	let Some(appservice) = appservice else {
		return Err!("Appservice '{appservice_identifier}' not found.");
	};

	let bridge_user_id = ruma::UserId::parse_with_server_name(
		appservice.registration.sender_localpart.as_str(),
		self.services.globals.server_name(),
	);

	let Ok(bridge_user_id) = bridge_user_id else {
		return Err!("Failed to parse bridge user ID");
	};

	// Drop the lock before doing async iteration
	drop(registrations);

	let rooms: Vec<_> = self
		.services
		.rooms
		.state_cache
		.rooms_joined(&bridge_user_id)
		.map(|room_id| room_id.to_string())
		.collect()
		.await;

	let count = rooms.len();
	if count == 0 {
		write!(
			self,
			"Appservice '{appservice_identifier}' bridge user is not in any rooms."
		)
		.await
	} else {
		let list = rooms.join("\n- ");
		write!(
			self,
			"Rooms with '{appservice_identifier}' bridge user ({count}):\n- {list}"
		)
		.await
	}
}

#[admin_command]
pub(super) async fn diagnose(&self, appservice_identifier: String) -> Result {
	use futures::io::AsyncWriteExt;

	let registrations = self.services.appservice.read().await;
	let appservice = registrations.get(&appservice_identifier);

	let Some(appservice) = appservice else {
		return Err!(
			"Appservice '{appservice_identifier}' not found in memory. Check if it is registered."
		);
	};

	// Collect registration info before dropping lock
	let url = appservice.registration.url.clone();
	let sender = appservice.registration.sender_localpart.clone();
	let as_token_len = appservice.registration.as_token.len();
	let as_token_prefix = appservice.registration.as_token[..8.min(as_token_len)].to_owned();
	let users_debug = format!("{:?}", appservice.users);
	let aliases_debug = format!("{:?}", appservice.aliases);

	drop(registrations);

	write!(
		self,
		"## Diagnostic: {appservice_identifier}\n\n\
		 **Registration:**\n\
		 - URL: `{}`\n\
		 - Sender localpart: `{sender}`\n\
		 - Token prefix: `{as_token_prefix}...`\n\
		 - User namespace: `{users_debug}`\n\
		 - Alias namespace: `{aliases_debug}`\n",
		url.as_deref().unwrap_or("<none>"),
	)
	.await?;

	// Bridge user status
	let bridge_user_id = ruma::UserId::parse_with_server_name(
		sender.as_str(),
		self.services.globals.server_name(),
	);

	if let Ok(bridge_user_id) = bridge_user_id {
		let exists = self.services.users.exists(&bridge_user_id).await;
		let deactivated = self
			.services
			.users
			.is_deactivated(&bridge_user_id)
			.await
			.unwrap_or(false);

		let room_count: usize = self
			.services
			.rooms
			.state_cache
			.rooms_joined(&bridge_user_id)
			.count()
			.await;

		write!(
			self,
			"\n**Bridge user** (`{bridge_user_id}`):\n\
			 - Exists: {exists}\n\
			 - Deactivated: {deactivated}\n\
			 - Joined rooms: {room_count}\n"
		)
		.await?;
	} else {
		write!(self, "\n**Bridge user:** Failed to parse user ID\n").await?;
	}

	// Cache state
	let (cache_len, cache_cap) = self
		.services
		.rooms
		.state_cache
		.get_appservice_in_room_cache_usage();

	write!(
		self,
		"\n**Cache:** {cache_len} rooms cached (capacity {cache_cap})\n"
	)
	.await?;

	// Sending queue
	let dest =
		service::sending::Destination::Appservice(appservice_identifier.clone());
	let queued: usize = self.services.sending.db.queued_requests(&dest).count().await;
	let active: usize = self
		.services
		.sending
		.db
		.active_requests_for(&dest)
		.count()
		.await;

	write!(
		self,
		"\n**Sending queue:**\n\
		 - Queued events: {queued}\n\
		 - Active requests: {active}\n"
	)
	.await?;

	// URL reachability
	if let Some(ref url_str) = url {
		let test_url = if url_str.ends_with('/') {
			format!("{url_str}health")
		} else {
			format!("{url_str}/health")
		};

		let result = self
			.services
			.client
			.appservice
			.get(&test_url)
			.timeout(std::time::Duration::from_secs(5))
			.send()
			.await;

		match result {
			| Ok(resp) => {
				let status = resp.status();
				write!(self, "\n**URL reachability:** `{test_url}` -> {status}\n")
					.await?;
			},
			| Err(e) => {
				write!(self, "\n**URL reachability:** `{test_url}` -> FAILED: {e}\n")
					.await?;
			},
		}
	} else {
		write!(self, "\n**URL reachability:** No URL configured\n").await?;
	}

	Ok(())
}
