# Deferred FilmCraft changes

Update this log when an upstream sync defers a FilmCraft change. Record the upstream
PR or commit, why Botanical is deferring it, and what would prompt a review. Keep
the entry when the decision changes and link to the Botanical PR that includes it.

## Live agent mode

- **Upstream** [FilmCraft PR #5461](https://github.com/storytold/filmcraft/pull/5461)
  and [PR #5594](https://github.com/storytold/filmcraft/pull/5594), which lets agents use
  the open window through a setting in the app.
- **Status** Deferred in the sync through FilmCraft `7b3de290`. PR #5594 was deferred in the
  review of `23668c5f`.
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

## UI framework port

- **Upstream** [FilmCraft PR #5581](https://github.com/storytold/filmcraft/pull/5581) and its
  follow-ups [#5652](https://github.com/storytold/filmcraft/pull/5652) through
  [#5661](https://github.com/storytold/filmcraft/pull/5661)
- **Status** Deferred in the review of FilmCraft `23668c5fd8e31b9ebe5bc6fabc0208b37eabef12`.
  Upstream history is merged through `01528aad734795d8a78eb8149d18fb7f6035d48e`, the last
  commit before the port. Later changes that work without it were cherry-picked:
  #5116, #5117, #5221, #5298, #5534, #5541, #5560, #5632, #5651 and #5693.
- **Why** The port rebuilds every panel and removes the theme, brand, icon and menu files that
  Botanical customizes. Botanical is following its own CapCut-style design. The port also
  saves projects in schema v22, which current Botanical builds cannot open. An open report
  describes [about 6 fps on a 300-clip sequence](https://github.com/storytold/filmcraft/issues/5686)
  after the port.
- **Behaviour brought over separately** Built on Botanical's current panels: deleting several
  selected keyframes in one step, cancelling a mixer move with Escape, keeping a camera key
  pressed as multi-camera playback stops, and showing how far a stopped export got.
- **Revisit when** FilmCraft has resolved issue #5686 and shipped a release with the port, and
  Botanical has decided whether to move its design and project library to the framework.

## Hindi menu option and font picker families

- **Upstream** [FilmCraft PR #5551](https://github.com/storytold/filmcraft/pull/5551) and
  [PR #5715](https://github.com/storytold/filmcraft/pull/5715)
- **Status** Deferred in the review of FilmCraft `23668c5f`.
- **Why** Both are written against the UI framework port and conflict with Botanical's UI code.
- **Revisit when** Botanical takes the UI framework port or needs either change on its own.

## FreeBSD packages in signed nightlies

- **Upstream** [FilmCraft PR #5716](https://github.com/storytold/filmcraft/pull/5716)
- **Status** Excluded in the review of FilmCraft `23668c5f`.
- **Why** Botanical ships Mac packages and has removed the upstream nightly workflow.
- **Revisit when** Botanical adds FreeBSD packages.
