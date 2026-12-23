# How cure is put together, and why

cure answers one question: **what did my agents leave behind, and what can I
safely let go of?** It is not a system monitor. Everything on screen is either
something you might clear or something you need to know before clearing it.

## The idea

One list. Every row is a *thing left around*, whatever its kind:

| kind | example | cleared by |
|---|---|---|
| worktree | `fix-cart-rounding`, merged | removing it, its branch and what runs in it |
| running | `vite :5199`, its folder is gone | stopping it |
| branches | `14 merged branches` in one repo | deleting them |
| build files | `storefront/target`, not built in 3 weeks | deleting the folder |

Rows are grouped by how sure we are, never by kind:

1. **Can go**: nothing would be lost. Swept with one key.
2. **Gone quiet**: nobody has touched it in a week, but there is something in it.
3. **In progress**: recent work, or somebody is in there right now.
4. **Kept**: pinned worktrees, and main checkouts that are worth a mention.

Each row says why in plain words, as short as they come: `merged`,
`squash-merged`, `2 commits, 3 unsaved files`, `its folder is gone`,
`left running in checkout-redesign`.

## Promises

These are the product. A change that breaks one is a bug, however nice it looks.

- **"Can go" means nothing is lost.** All of its commits are in the base branch
  (merged, squashed or cherry-picked), nothing is uncommitted, no hand-made
  ignored files (`.env`, a database) differ from the main checkout, and nobody
  is using it. In doubt, it is not in this group, and the row says what the
  doubt is. If git fails, that is a doubt.
- **Clearing a worktree or a branch can be undone.** Before removing, cure
  keeps the commits, the uncommitted files and the hand-made ignored files.
  `u` brings back the last clearing. If the copy cannot be made, nothing is
  removed.
- **A worktree with somebody in it is never swept.** A live agent, an editor, or
  the shell cure was started from.
- **Only what was shown is touched.** The confirmation, `--dry-run` and the
  execution all use the same `Plan`. Each step checks again, right before
  acting, that the thing is still what it was when the plan was made. A process
  is identified by pid *and* start time.
- **Looking changes nothing.** Scanning writes nothing to a repository: no index
  refresh, no objects, no refs. No network either.
- **Quiet when idle.** No redraw without a reason, no animation without an event.
  Under 1% of one core with the window open.

## Character

The magic is in the moment, not on the furniture. cure comes from magical-girl
shows, where an ordinary day is ordinary and the transformation is spectacular.
So the screen is calm: the terminal's own background, plain words, a lot of
space, two colours with a meaning. When you clear something, it gets its second
of sparkle.

- **The heart** in the corner is the only ornament. It is empty when a lot has
  been left behind, fills as you clear, and is whole when nothing can go.
- **Rose** is cure's own colour: the cursor, marks, the heart, keys.
- **Amber** means careful: work that exists only here.
- Everything else is the terminal's foreground in three strengths. Not a third
  hue, no matter how useful it looks.
- **Two signs**, both with a meaning: `✦` marked to be cleared, `♡` kept.
  Never as decoration. (A live agent is a `●`.) No emoji, no kaomoji.
- **Voice**: short, warm, plain, lower-key than you think. Full sentences only in
  the line next to the heart. No exclamation marks, no "purify", no "banish", no
  jokes in the way of a decision. Good: `Nothing left behind.`
  `6 worktrees cleared, 1.2 GB back. u undoes it.`
- **Never say something twice.** One place for each fact. Numbers have units.
- Motion lasts under a second and a half, never blocks a key, and is off with
  `--calm`, `CURE_CALM=1`, `NO_COLOR` or fewer than 256 colours.

## The screen (100 columns)

```

   ▄▄ ▄▄    cure                                                   memory 2.4 of 15.7 GB
   █████    7 things can go. You'd get back 460 MB of disk and        disk 212 GB free
    ▀█▀     1.0 GB of memory.

   Can go                                          running              memory    disk   idle
 ▌ idempotency-keys     billing-api   merged              rust-analyzer   393 MB   67 MB     3d
   fix-cart-rounding    storefront    merged              vite :5174      223 MB   57 MB     1d
 ✦ upgrade-react-20     storefront    squash-merged       tsserver        253 MB   86 MB     3d
   ghosty               notes         folder is gone                                         8d
   vite :5199                         its folder is gone                  153 MB             2h

   Gone quiet
   search-facets        storefront    6 commits, 6 unsaved files  next :3000 …

   In progress
   checkout-redesign    storefront    4 commits, 4 unsaved files  ● claude, vite :5173 …

   Kept
 ♡ a11y-pass            storefront    demo for friday
   storefront                         main checkout       storybook :6006

   space mark   x clear   s sweep 7   enter open   tab running   ? keys
```

- The name comes first and is never cut before the other columns have given way.
  Branch names that only repeat the folder name are not shown. The repo column
  goes when there is only one repo, or no room.
- `enter` or `→` opens a row in place: path, branch, what is not in the base
  branch, unsaved files, and each process on its own line, which the cursor can
  reach so that one server can be stopped alone. `←` closes.
- `tab` is the other view, **Running**: every dev process and agent, heaviest
  first, with port, where it runs and since when. Same keys.
- Confirmation is a sheet at the bottom, in place of the key line, so the list
  stays readable above it. It says exactly what happens and what is kept.
- One line of keys, only those that do something on this row. The rest is
  under `?`.
- Works from 60x16 up. Content stops growing at 124 columns.

## Parts

```
src/model.rs      what there is: World, Worktree, Unit, Item, Plan. No logic to speak of
src/scan/         reads the machine: repos, git, disk, processes. Never writes
src/triage.rs     World -> Vec<Item>. Pure. All judgement lives here
src/act/          Plan, run, undo. The only code that changes anything
src/engine.rs     threads: runs scans and plans, sends Updates
src/cli.rs        cure ls / sweep / clear / stop / undo: for scripts and agents
src/tui/          the screen
  surface.rs      cells, styles, diffed output
  theme.rs        roles -> colours for dark, light, 256, 16 and no colour
  view.rs         App -> Surface. Pure
  app.rs          state and keys
  magic.rs        the heart and the sparkle
src/demo.rs       a pretend machine for `cure --demo`, tests and screenshots
```
