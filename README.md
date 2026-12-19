# Blechadler

Discord bot of Gruppe Adler, written in Rust.

- `/ts` shows who is on the TeamSpeak server. The bot also announces who joins and leaves.
- `/offtopic` creates, edits, archives and sorts offtopic channels.
- `/leet` shows when a message was sent, down to the millisecond, and how far away from 13:37 that was.
  Also available with a right click on a message > Apps > **Leet-Zeit anzeigen**.
- Right click on a message > Apps > **Zur Galerie hinzufügen** adds its images and YouTube videos to the
  [gallery](https://gruppe-adler.de/ueber-uns/eindruecke) on the homepage.

## Configuration

Copy `config/config_sample.json` to `config/config.json`. Another path can be set with `BLECHADLER_CONFIG`.

`leet.time` is the time `/leet` compares with, by default `13:37`. It's always German time.

The gallery needs:
- `gallery.discordChannelIDs`: the channels in which the command works. Their topic should tell that
  everything posted there can be published on the homepage.
- `gallery.allowedRoles`: who can add something, including messages of others
- `gallery.token`: the same value as `GALLERY_TOKEN` on the homepage. The environment variable `GALLERY_TOKEN` also
  works and takes precedence.

`gallery.url` is the address of the API, by default the one of the real homepage. It has to start with `https://`,
except for `localhost` and `127.0.0.1`, e.g. to test with a local homepage.

Channels made with `/offtopic create` are hidden from `@everyone`, but can be seen with their new role and by the bot.
Everything else is taken over from the permissions of the category, so roles which are allowed to see the category can
also see all new channels.

Without channels, roles and token the gallery is disabled. `/offtopic` is disabled without its two categories.

`RUST_LOG=blechadler=debug` shows more logs.

## Importing older posts

Everything which was posted in the gallery channels before can be imported once. This runs on any computer, next to the
running bot. Threads are not included.

1. Turn on the **Message Content Intent** of the bot in the [Developer Portal](https://discord.com/developers/applications).
   Otherwise Discord hides the attachments. It isn't needed for anything else, so turn it off again afterwards.
   The bot also needs the permissions to view the channels and to read their history.
2. `cargo run -- --gallery-export gallery-export` downloads everything to the folder `gallery-export`. If it was
   interrupted, start it again.
3. Open `gallery-export/index.html`, choose what should be published, and save the selection.
4. `cargo run -- --gallery-import gallery-export ~/Downloads/galerie-auswahl.json` shows the address and asks before it
   uploads. It can be repeated, because nothing is added twice. But things which were deleted on the homepage in the
   meantime are added again.

Use `BLECHADLER_CONFIG=config/production.json` to do this with another config than the one for development.

## Development

```sh
cargo run
cargo test
cargo clippy --all-targets
cargo run -- --check-config
```

The tests use fake servers, so they need neither Discord nor TeamSpeak.

## Deployment

Every push to `rewrite` publishes `gruppeadler/blechadler:rewrite` after all checks have passed, and watchtower
then updates the running container. Each image is also tagged with its commit, which can be used to go back.

When the bot stops, it waits up to a minute for running commands. Docker and watchtower kill it after ten seconds, which can
interrupt gallery uploads. To prevent that, set `stop_grace_period: 1m` for the container and `--stop-timeout 60s` for
watchtower.

The container runs as `nobody` (id 65534) and not as root. `config.json` contains secrets, so only this user should be
able to read it:

```sh
sudo chown 65534:65534 config/config.json
sudo chmod 600 config/config.json
```

The server query of TeamSpeak isn't encrypted, not even the password. So the bot should reach it without the internet in
between, e.g. on the same server, in a private network, or through a VPN or SSH tunnel. Set `teamspeak.ip` and
`teamspeak.port` to that address.
