# Decisions

Choices made along the way that the plan leaves open, or where it was not followed to the letter.

## Milestone 1

- **Crate name.** The package stays `Rustonic`, as IntelliJ created it. The program and the image are called `rustonic`.
- **Environment variables.** `RUSTONIC_` plus the setting in capitals, with `__` after the section name. Unknown `RUSTONIC_` variables are logged and ignored, because engines such as Kubernetes add some of their own. Music folders are a list of tables and can only be set in the file.
- **Unknown settings in the file** stop startup, so that a typing error cannot go unnoticed.
- **Secret files** are read at startup. A missing or empty one stops startup, even before the milestone that uses it.
- **An unavailable music folder** is only a warning, because the disk may be mounted later.
- **First migration.** It creates only `users`, whose columns the plan lists. Each later table arrives with the milestone that uses it.
- **Alpine Linux** is the base image, because its ffmpeg package is small. The program is therefore linked against musl.
- **Stopping.** Open requests get 5 seconds to finish, then their connections are closed. The whole stop stays under the 10 seconds of the contract.
- **SQLite temporary files** are kept in memory, because the container has no writable `/tmp`.
- **Extra crates.** `serde`, `serde_path_to_error`, `toml` and `tracing-subscriber` are not in the plan's table. They read the configuration, name the setting in error messages and print the log.

## Milestone 2

- **Accepted advisory.** `openidconnect` 4.1 depends on `rsa` 0.9, which has RUSTSEC-2023-0071. It leaks private keys through timing, but the server only checks signatures with the provider's public keys. The owner approved ignoring this one advisory on 2026-12-20. Remove the exception when `openidconnect` moves to `rsa` 0.10.
- **The state is also kept in a cookie**, so a sign-in can only be finished in the browser that started it. The database holds only its hash.
- **Starting a sign-in is a POST request**, because it changes the database. The origin check covers it like every other form.
- **Shared-secret signatures** are refused because the token verifier is never given the client secret, whatever the provider's discovery document offers.
- **Signing keys** are loaded with the discovery document and loaded once more when a signature cannot be verified, because providers change their keys. Other changes to the discovery document need a restart.
- **A failing userinfo request refuses the sign-in.** Continuing without it could miss the groups.
- **A groups claim that is neither a string nor a list** counts as missing.
- **Display name.** It is the username claim, updated at every sign-in. The username in the database never changes.
- **Taken usernames** are compared without regard to ASCII case, so `Ann` and `ann` cannot both exist. A user without a username claim is called `user`, with a number if needed.
- **Refused, disabled and deleted users.** A refusal because of a group ends all sessions and sets `sign_in_refused`, and the next successful sign-in clears it. Signing in does not bring back a disabled or deleted user.
- **Signing out** ends the session here, not at the provider.
- **Certificates** are checked against the system's certificate store, so a provider with a private certificate authority can be used.
- **Extra crates.** `reqwest`, in the version `openidconnect` uses, and `serde_json`. Tests also use `rsa` to create keys for the fake providers.
