# Identity providers

Rustonic works with standard OpenID Connect providers. The settings below come from the providers'
documentation, read on 2026-12-23.

| Provider | Tested with a real one | Tested with a simulated one |
|---|---|---|
| Pocket ID | Sign-in and SCIM (reported 2026-12-23) | Sign-in and SCIM |
| Authelia | No | Sign-in |
| authentik | No | Sign-in and SCIM |

## What every provider needs

- A **confidential** client, that is, one with a client secret.
- The callback URL `https://music.example.com/auth/callback`: your `public_url` plus `/auth/callback`.
- PKCE with `S256`. Rustonic always uses it, so the provider can require it.
- **Asymmetric signatures**, such as RS256. ID tokens signed with the client secret (HS256) are refused.
- `client_secret_basic` or `client_secret_post` for the token request.
- The issuer exactly as in the provider's discovery document, including any slash at the end. To see it,
  open the issuer's address plus `/.well-known/openid-configuration` and look for `issuer`.
- The client secret in a file, named by `oidc.client_secret_file`.

People should be let in at the provider. `allowed_group` is for providers that cannot do this. Members
of `admin_group` are administrators, and members of `shares.allowed_group` may share music. A music
folder can also name groups, as shown below.

Rustonic learns who is in these groups at every sign-in and, with SCIM, at every sync. **Without SCIM**,
someone who joins or leaves a group has to sign in again on the web page before that changes anything.
`oidc.max_login_age` sets how long that can take at most. **With SCIM**, the next sync is enough, also for
apps and open web pages:

- The groups must be synced too, under **exactly the name** they have in the groups claim. The administrator
  page names those that the sync does not have. For them, only the sign-in counts.
- Leaving `allowed_group` blocks the account and its API keys until the person is in the group again.
- If a group is deleted or no longer synced, its members lose what it gave them, until they sign in again
  and the claim still names it.
- Whichever came last counts, the sync or the sign-in.

If a music folder names groups, only their members and administrators can use it:

```toml
[[music_folder]]
name = "Family"
path = "/music/family"
groups = ["family"]
```

The administrator page lists the folders of each user.

Do not put a forward-auth check in front of `/rest` or `/scim`, because music apps and the user sync
cannot pass it.

## Pocket ID

In Pocket ID:

1. Create a client of the type **Confidential**, turn its **PKCE** switch on, and add the callback URL.
2. On the **Access** tab, under **Who can sign in**, choose **Selected groups** and tick the groups that
   may use the server. A new client lets nobody in.
3. Create a client secret on the **Credentials** tab.

```toml
[oidc]
issuer = "https://id.example.com"             # Pocket ID's APP_URL
client_id = "the client ID"
client_secret_file = "/run/secrets/oidc_client_secret"
provider_name = "Pocket ID"
scopes = ["openid", "profile", "email", "groups"]
admin_group = "music-admins"
```

Users can untick `groups` when they sign in. Then the groups from the user sync count. Without it, they are
not administrators until they sign in again, and see only the music folders that are open to everyone.

**User sync:** turn on **SCIM provisioning** in Pocket ID's features and set `scim.token_file` in
Rustonic. On the client's **SCIM** tab, enter `https://music.example.com/scim/v2` and the same token.
Pocket ID syncs 5 minutes after a change and every hour.

- Pocket ID sends the same value as `externalId` and as `sub`, so synced users match the accounts they
  sign in to. Its documentation does not say so, but it was confirmed with a real Pocket ID.
- **Give each group that Rustonic uses the same Name and Friendly Name.** The sync sends the friendly name,
  but signing in sends the name, and the configuration needs one that fits both.
- Only the groups ticked on the **Access** tab are synced, if access is limited to groups. Tick
  `music-admins` and the others that the configuration names too.
- Also tested with a real Pocket ID: the sync adds a new user, makes them an administrator when they
  join the admin group, takes that away when they leave it, and handles the user's removal.
- Users who may no longer sign in to the client are deleted at the next sync. Rustonic then revokes
  their keys, but keeps their playlists and play counts.

## Authelia

```yaml
identity_providers:
  oidc:
    authorization_policies:
      music:
        default_policy: 'deny'
        rules:
          - policy: 'two_factor'
            subject: 'group:music'
    clients:
      - client_id: 'rustonic'
        client_name: 'Rustonic'
        client_secret: '$pbkdf2-sha512$...'   # the hash; Rustonic gets the secret itself
        public: false
        authorization_policy: 'music'
        require_pkce: true
        pkce_challenge_method: 'S256'
        redirect_uris:
          - 'https://music.example.com/auth/callback'
        scopes: ['openid', 'profile', 'email', 'groups']
        token_endpoint_auth_method: 'client_secret_basic'
```

```toml
[oidc]
issuer = "https://auth.example.com"           # the address of Authelia
client_id = "rustonic"
client_secret_file = "/run/secrets/oidc_client_secret"
provider_name = "Authelia"
scopes = ["openid", "profile", "email", "groups"]
admin_group = "music-admins"
max_login_age = "90d"
```

- Authelia sends the username and the groups only from its userinfo endpoint. Rustonic asks there, so
  no claims policy is needed.
- We found no SCIM in Authelia's documentation. Someone you remove there can keep using their music app,
  so set `max_login_age`, or disable them on Rustonic's administrator page, which works at once.

## authentik

In authentik:

1. Create an application with an OAuth2/OpenID provider of the type **Confidential**, and add the
   callback URL under **Redirect URIs**.
2. Select a **Signing Key**. Without one, authentik signs with the client secret, and Rustonic refuses
   the sign-in.
3. In the application, bind the group that may use the server on the **Policy / Group / User Bindings**
   tab. Without a binding, everyone may.

```toml
[oidc]
issuer = "https://authentik.example.com/application/o/rustonic/"   # with the application's slug
client_id = "the client ID"
client_secret_file = "/run/secrets/oidc_client_secret"
provider_name = "authentik"
# authentik sends the groups with `profile`.
scopes = ["openid", "profile", "email"]
admin_group = "music-admins"
```

Keep the slash at the end of the issuer. If the provider's **Issuer mode** is not the default, the
issuer is `https://authentik.example.com/`.

**User sync:** set `scim.token_file` in Rustonic. In authentik, add a SCIM provider with the base URL
`https://music.example.com/scim/v2` and the same token, and add it to the application.

- Keep the default **Subject mode**, based on the user's hashed ID. Only then does the `externalId` that
  authentik sends match `sub`. Otherwise it needs a mapping of its own.
- authentik syncs after each change, and everything once an hour.
- Put people directly into the groups that Rustonic uses. The sync leaves out those who are only in a
  subgroup, so they lose the role at the next sync of the group.

## The SCIM token

Rustonic does not limit wrong guesses at this token, so make it random:

```sh
openssl rand -hex 32
```

## If signing in fails

The browser shows a general message, and the log names the check or claim that failed.

| Problem | Likely reason |
|---|---|
| Discovery failed | The issuer is wrong, often by a slash at the end, or the container cannot reach it |
| ID token refused, signature | The provider signs with the client secret. Select a signing key |
| The groups claim is missing | The scope or claim name is wrong, or the user did not agree to share it |
| Request refused, another origin | The page was opened at another address than `public_url` |
