# Interactive Biner workflow

Run `biner` in a terminal, or use `biner tui --project /path/to/workspace` to choose an exact directory. Both stdin and stdout must be terminals. Bare non-interactive invocations retain the CLI help behavior; scripts should use explicit commands such as `biner next --project /path/to/workspace --json`.

Home highlights where you are and selects the next safe action. Press **Enter** to open it. The explanation below the list follows your selection. **Tab** shows the exact folder, resolved root, recommendation and blockers. Biner does not search sibling folders or create a project on open.

- **M · Workflow map:** Follow an idea through setup, planning, design, development, QA, review, closure and the next iteration. Select any step to see what it requires. Enter opens the relevant tools, not a phase change. Visual steps are skipped for nonvisual sprints. Release planning is optional when closing locally.
- **I · Sprints & iterations:** A sprint groups small tasks around one goal. With no project, choose setup first, preview project initialization and confirm the files you want to create. Return with **I** and press **A** to plan. Give the goal and first task, check the suggested ID and choose a target for a mixed project. Use Space to choose a visual surface if applicable. Review and apply to save a plan. Starting it is separate.
- **Iterate:** Open a completed sprint, read its outcome and press **N**. Choose a new goal and tasks. The [follow-up plan](workspace.md#plan-a-follow-up) links back to the old spec without inheriting its checks. To change the next unfinished task instead, open its planned, active or paused sprint and choose **Revise task**. Replacing that brief clears its previous check.

Choose **All actions** or press `/` to search by label or command, such as `refs` or `sprint list`. This is a local filter, not a shell. Unavailable actions explain what is missing and cannot run. Esc closes search without moving focus. The reference and rule libraries keep `/` for their own filters; use Ctrl+K for All actions there.

## Learn

In 0.26.0 or later, press **L** on Home or search for `learn`. **What should I do now?** explains the recommendation for this folder. Use **↑ / ↓** to pick another question and **Tab** to read the full example on a small screen. From the list, **Enter** opens the real tool without changing files or starting work. **Esc** returns to the question.

For a first exercise, choose **How do I test an idea?** Open **Known problem**, enter who you can reach, press **Tab** and describe the problem. Press **Enter** to preview the research prompt. You can back out without saving anything. In Discovery, **L** still opens the Prompt Library. Press **H** outside a form to get back to Home.

## Keys

| Key | Action |
| --- | --- |
| ↑ / ↓, Enter | Move and open the selected action. |
| L | Open Learn from Home. In Discovery, open the Prompt Library. |
| ? | Show the current shortcuts, full working directory and resolved root. |
| / or Ctrl+K | Find an action. Library filters take precedence over `/`. |
| ← / →, Enter | In a confirmation, choose Cancel (default) or Apply, then confirm. Scroll the target and proposed change with ↑ / ↓. |
| Tab | Toggle full details and the action list; return to the list before applying a plan. In forms, move between fields. |
| PgUp / PgDn | Scroll details, or move through a compact action list. |
| Space | Cycle a choice in a form or toggle a selected optional rule. |
| Esc / H / Ctrl+C | Cancel or go back / Home / exit. Esc on Home also exits. H is ordinary text inside a form. |
| W / M | Enter a path, preview the folder and root, then explicitly switch this session only / open or close the read-only workflow map. |
| I / N | Browse sprints and iterations / plan an iteration from a completed sprint. |
| R / O / Q | Open Rules Library / OMP context / Visual Standards. |
| A / E / S | Add an item, edit it or save a preset, when advertised. In a discovery prompt, S saves a printable file. |
| D / P | Choose reference storage / preview selected images or a study, when advertised. |
| C / J | Copy visible prompt or context / open the available JSON representation. |
| Ctrl+R | Reload the current workspace and rebuild a navigable page. |

In 0.28.0 or later, click a menu row or press Enter to open it. Scroll the wheel to move through a list or document. Confirm changes with the keyboard. Esc returns to the previous selection. Forms and search accept shortcut letters as text.

At 80×24 or larger, the workflow stays on the left while you open menus, forms, details and dialogs. The marker follows recorded progress, not the cursor. Smaller windows use a centered menu. Explanations sit beside the list when the content area has at least 84 columns, otherwise below it.

The sidebar shows the sprint selected by `biner next`, even when browsing history. `sprint-007` appears as **SPRINT 007**. Custom IDs keep their names rather than getting a number based on folder order. The title comes from `## Goal` in that sprint's `SPEC.md`, or the main heading of a migrated spec. If several sprints need a choice, use **I** to review them. An unconfigured folder has no current sprint. Use **Ctrl+R** to refresh after external changes.

Biner paints a dark background in color terminals. On truecolor and 256-color terminals with Unicode, binary digits drift in the margins while Home is idle. Use `NO_COLOR=1` for static monochrome, or `TERM=dumb` for ASCII controls and a plain wordmark. Unavailable actions and failures are labeled in text. Older builds may use a shorter map and a different Home menu; use `biner next --json` and `biner sprint list` for recorded progress.

## Common journeys

- **Empty folder:** open Discovery, select an entry point, and write who you can reach. Use C to copy the resulting prompt or S to save a new project-relative `.md` or `.txt` file. To print without the TUI, use `biner discover --mode no-idea --reach 'People I can interview this week'`. No paste or copy implies validation or grants permission to build.
- **Adopt or initialize:** choose Start or adopt a project. Preview a HANDOFF import, select the owner decision and any conflict policy, then explicitly apply the displayed plan. For a legacy migration, preview the mapping and approve the displayed digest; the original files stay intact. For a new project, select a platform and name before initializing.
- **Resume:** Open the recommended sprint to inspect the recorded phase. Choose an ID if there are multiple candidates. If paused, resume explicitly. Sprint actions use the observed revision. If another process or a branch switch changes the workspace, reopen the action with fresh state. Inspect interrupted changes under project files when recovery is available. The workflow map does not bypass gates.
- **Verify:** enter the command that actually ran, its exit code, a project-relative evidence file, and the observed outcome. Biner records the check rather than executing the entered text. Accept is a separate action; navigation, preview and copying never advance a brief. Closing with an outcome never deploys, submits or uploads anything.
- **Edit rules or prompts:** press E on an appropriate library page. `VISUAL` takes precedence over `EDITOR`; set it to an executable path, not a shell command line. Biner restores normal terminal input before opening the editor and reloads the workspace afterward. Rule edits use the CLI's validation. Use O and J to inspect the live rule decisions and resolved handoff context.
- **Reference and study previews:** press P where shown to open the selected images or export the original before/after study and open its local files. If no viewer is available, inspect the reported local paths. Switching storage and viewing an image never uploads content. A practice review cannot satisfy release checks.
