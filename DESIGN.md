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
| branches | `14 branches` of one repo, merged | deleting them |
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
  ignored files (`.env`, a database) differ from the main checkout, no filter
  hides a change from git (nbstripout: the output of a notebook), no other repo
  with work in it is inside, and nobody is using it. In doubt, it is not in this
  group, and the row says what the doubt is. If git fails, that is a doubt.
- **Clearing a worktree or a branch can be undone.** Before removing, cure
  keeps the commits, the uncommitted files and the hand-made ignored files. What
  git ignores or filters may be secret, so it is kept outside of the repo.
  `u` brings back the last clearing. If the copy cannot be made, nothing is
  removed. Another repo inside cannot be copied, so it has to be a download, like
  those in CMake's `_deps`: clean, and with nothing that its remote does not have.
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
  `6 worktrees cleared. 1.2 GB of disk back. u undoes it.`
- **Never say something twice.** One place for each fact. Numbers have units.
- Motion lasts under a second and a half, never blocks a key, and is off with
  `--calm`, `CURE_CALM=1`, `NO_COLOR` or fewer than 256 colours.

## The screen (100 columns)

```

    ▄▀▀▄▀▀▄   8 things can go.                                               7.1 of 31.2 GB memory
    ▀▀▀▀▀▀▀   You'd get back 568 MB of disk and 1.0 GB of memory.                 212 GB disk free
      ▀▀▀

    Can go                                                 running            memory    disk  idle
 ▌  fix-cart-rounding   storefront   merged                vite :5174         223 MB  188 MB    1d
  ✦ upgrade-react-20    storefront   squash-merged         tsserver           254 MB  236 MB    3d
    vite :5199                       its folder is gone                       153 MB            2d
    14 branches         storefront   merged                                                    12d
    ghosty              notes        folder is gone                                             8d

    Gone quiet
    invoice-pdf         billing-api  2 commits, 3 unsaved files                        48 MB    4w
    search-facets       storefront   6 commits, 6 unsaved  next :3000         334 MB  176 MB    2w

    In progress
    checkout-redesign   storefront   4 commits, 4 unsaved  ● claude +2        880 MB  212 MB   now

    Kept
  ♡ a11y-pass           storefront   demo for friday                                  131 MB   12d
    storefront                       main checkout         storybook :6006    163 MB            5h

    space mark   x clear   s sweep   enter open   tab running   ? keys
```

It is set like a table in print: no boxes, no lines, one left edge that names,
titles, keys and the heart share. What is not text hangs in the margin left of
it: the bar of the cursor, `✦`, `♡`, and `●` where there is no running column.

- **The line next to the heart** is where cure speaks. What matters is one bold
  sentence, below it what it means. News (`8 things cleared.`) takes its place
  for a few seconds or until the next key; a failure stays until a key is
  pressed. There is no logo; `?` says what this is.
- **Weight says what to read first.** Names in full strength, the why a little
  softer, repo and units faint. Amber only on work that nobody has touched in a
  week: in "In progress", unsaved work is the normal case.
- **Columns give way in this order** as the screen gets narrower: the second and
  third program of a row (`claude +2`), space between columns, the last word of
  `6 unsaved files`, the repo (it also goes if there is only one), idle, the
  running column (an agent then is a `●` in the margin), disk, memory. A name is
  cut only if there is nothing else left; but a few long ones do not take the
  room of everybody else. A reason that is long flows on into the running column
  if nothing runs there. A column with nothing in it is left out.
- **A worktree next to its repo** (`billing-api-invoice-pdf`) is called what is
  left without the repo, which stands beside it. Both names work on the command
  line.
- `enter` or `→` opens a row in place: branch, folder, what is not in the base
  branch, unsaved files, and each program on its own line, which the cursor can
  reach so that one server can be stopped alone. `←` closes. Branch names that
  only repeat the folder name are shown nowhere else.
- `tab` is the other view, **Running**: every dev program and agent, in two
  groups, **Left behind** and **In use**, with where it runs, since when, memory
  and cpu. Same keys. A program shows once it has run for ten seconds; agents
  start and end a `cargo check` too often to list them all.
- **Asking first.** Confirmation is a sheet at the bottom, in place of the key
  line. What it is about stays lit in the list, all else goes faint. The sheet
  does not repeat the list as a list of steps; it says what happens, in facts:
  *removes*, *deletes*, *stops*, *careful* (somebody is in there), *only here*
  (what is kept for undo), *stays* (asked for, but not possible). An agent that
  would be stopped is named first, in amber, with what it is doing. The worktrees
  are named only if some of their rows are out of sight.
- **Clearing is seen where it happens.** The row says `clearing`, then turns into
  light and is gone. Gaps close together, not one by one, so that the list does
  not twitch. The finish belongs to three or more things that all went well. The
  list can be used all the while: what is said yes to during a plan comes after
  it. A step that takes long twinkles. What could not be cleared stays, with the
  reason on its row.
- **A frame costs bytes.** The light of a finish is up to 70 KB a frame on a large
  screen, so after a big frame the next one waits, longer over ssh. It is a
  function of the time, so fewer frames are as fast.
- **The list stands still.** The cursor stays on its row, and the row where it is
  on the screen, whatever comes and goes. Order is by weight in coarse steps;
  while the first sizes come in, by name. Memory moves only if it changed by
  more than a few percent. Nothing is said about a program on its own before all
  repos are known.
- One line of keys, the same from row to row, so that it can be learned and does
  not flicker while the cursor moves. An opened row adds what can be done with it
  (diff, keep, trim). The rest is under `?`, with what the four groups mean.
- Works from 60x16 up. Content stops growing at 124 columns and then stands in the
  middle, like a page: longer rows cannot be followed by eye, and one side of a
  screen left empty looks like something is missing.

### Colours

`theme.rs` asks the terminal for its background and blends every colour towards
black or white until it can be read on it: 4.5:1 for anything that must be read,
3:1 for captions. Terminals that do not answer get colours that are safe on the
usual backgrounds. With 256 colours the roses are picked by hand, because the
nearest ones are salmon and grey. With 16, and without colour, weight and the bar
of the cursor do the work.

## Parts

```
src/model.rs      what there is: World, Worktree, Unit, Item, Plan. No logic to speak of
src/scan/         reads the machine: repos, git, disk, processes. Never writes
src/triage.rs     World -> Vec<Item>. Pure. All judgement lives here
src/act/          Plan, run, undo. The only code that changes anything
src/engine.rs     threads: runs scans and plans, sends Updates
src/cli.rs        cure ls / sweep / clear / stop / undo: for scripts and agents
src/tui/          the screen
  mod.rs          the loop: keys and updates in, a picture out if something changed
  terminal.rs     setting it up, restoring it whatever happens, asking for its colours
  surface.rs      cells, styles, diffed output
  theme.rs        roles -> colours for dark, light, 256, 16 and no colour
  app.rs          state and keys. No I/O: what has to be done outside is an `Effect`
  view.rs         App -> Surface. Pure
  words.rs        the sentences of the screen
  pager.rs        `d`: the diff, in the pager git uses
  magic.rs        the heart and the sparkle
src/demo.rs       a pretend machine for `cure --demo`, tests and screenshots.
                  CURE_DEMO_SCENE=tidy, empty or stubborn shows other days
```
