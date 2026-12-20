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
