# Backup

Four things are worth a backup:

- **The database**, with the accounts, API keys, playlists, stars and play counts. Use the command below:
  a plain copy of a running server's files can be damaged.
- **The configuration file.**
- **The secrets**: the client secret and the SCIM token. You can also create new ones instead.
- **`/data/share.key`**, if sharing is on. Without it, the server creates a new key: the links that people
  already have stop working, and music apps show new ones for the same shares. Keep it apart from the
  database, because both together are enough to open every share.

`/cache` fills itself again, and the server never changes the music.

## Making one

The command works while the server runs. Replace `podman` with `docker` if you use that.

```sh
podman exec rustonic rustonic backup /data/backup.db
podman cp rustonic:/data/backup.db "rustonic-$(date +%F).db"
podman exec rustonic rm /data/backup.db
```

It never replaces a file, so the last line is needed before the next backup. The copy is checked before
the command reports success.

Keep the copy private. Keys and sessions are in it only as hashes, but it also has the names of the users,
what they listen to, and the ListenBrainz tokens as plain text.

## Restoring one

1. Stop the server.
2. In the `/data` folder, delete `rustonic.db`, `rustonic.db-wal` and `rustonic.db-shm`. A leftover `-wal`
   file from the old database can damage the restored one.
3. Copy the backup there as `rustonic.db`. The server's user must be allowed to read and write it.
4. Put the configuration, the secrets and `share.key` back, and start the server.

Music apps keep working with their keys. Keep the same `oidc.issuer`, because users are recognized by it,
and the same names of the music folders. Their paths may be different.

The server has to be the same version or a newer one. An older one refuses to start with the database.
