# OpenSubsonic API schema

`openapi.json` is the OpenSubsonic API description, version 1.16.1, from
<https://github.com/opensubsonic/opensubsonic.github.io> (`openapi/openapi.json`), copied on
2026-12-21. It is licensed under the Apache License 2.0, like the rest of that repository.

The integration tests check every JSON answer of `/rest` against the `<Method>Response`
schema in it, and against `SubsonicResponse` for methods that have no schema of their own.
To update it, replace the file and run `cargo test`.
