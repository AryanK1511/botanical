# Deferred FilmCraft changes

Update this log when an upstream sync defers a FilmCraft change. Record the upstream
PR or commit, why Botanical is deferring it, and what would prompt a review. Keep
the entry when the decision changes and link to the Botanical PR that includes it.

## Live agent mode

- **Upstream** [FilmCraft PR #5461](https://github.com/storytold/filmcraft/pull/5461)
- **Status** Deferred in the sync through FilmCraft `7b3de290`.
- **Why** Live mode sends agent edits to the editor session the user is working in.
  Botanical’s planned workflow lets the user keep editing their timeline while agents
  work on isolated versions. The user can then review and apply selected edits.
- **Revisit when** Botanical has a use case for direct edits to the active timeline
  and its MCP entry points enforce the required read and write roots.

## Windows nightly signing test

- **Upstream** [FilmCraft commit 3020020e](https://github.com/storytold/filmcraft/commit/3020020e09d8e41e4ee9bfc6c27e2305c4e254e4)
- **Status** Excluded from the sync through FilmCraft `7b3de290`.
- **Why** The fix updates a fixture in the Windows nightly signing test. Botanical
  ships Mac packages and has removed that test.
- **Revisit when** Botanical adds Windows packages and a Windows signing pipeline.
