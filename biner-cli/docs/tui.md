# Interactive Biner workflow

Run `biner` in a terminal or `biner tui --project /path/to/workspace` to choose an exact directory. Both stdin and stdout must be terminals. Bare non-interactive calls still print help. For automation, use explicit commands such as `biner next --project /path/to/workspace --json`.

## Beranda

The 0.32.0 Indonesian terminal guide starts with **Mau mulai dari mana?** in a new folder. Click a choice or its description, or use **↑ / ↓** and **Enter**. In an existing workspace, **Langkah berikutnya** follows local progress. **Tab** on Beranda shows the working directory, resolved root, task, blockers, missing evidence and command details. Biner does not read chat history, scan sibling projects or create files on open.

- **Starting from scratch:** choose **Saya belum punya ide**. Use **Space** or click to mark several interests, or leave all unchecked for open research. If you already know a problem or idea, pick that instead and describe it. **Enter** moves to the people you can reach. Enter again generates a prompt. **Tab** on the second question opens optional market, founder, budget, goal and platform overrides. **Esc** goes back without losing the earlier answer. **Ctrl+G** generates a prompt immediately.
- **Research ready:** **Enter** or **C** copies the prompt, **Tab** reads it, and **S** saves a new project-relative `.md` or `.txt` file after confirmation. Paste the prompt into OMP yourself. After research, choose **Tinjau hasil riset**, or **Saya sudah punya hasil riset** on a fresh start. A root `HANDOFF.md` offers review; it is never imported automatically. Review the file or preview an explicit owner decision without one. STOP points to project files, TEST to validation prompts and BUILD to setup. Copying, saving and reviewing never approve work. Biner cannot infer an unfinished OMP conversation after you quit.
- **Ready to build:** choose **Siapkan proyek** for this folder or **Buka proyek di folder lain** to switch. Setup prioritizes existing specs, supported Markdown documents or tool requirements for existing code. Additional actions are under **/**.
- **Configured project:** choose **Rencanakan sprint pertama**. A sprint groups tasks around one goal. Give a goal and first task, check the suggested ID and choose a target for a mixed project. Select a visual surface only for design work. Review and save the plan. Starting it requires a separate confirmation.
- **Work in progress:** open the current development task directly when eligible, or inspect the recommended sprint. If Biner asks you to **Pilih sprint**, compare the IDs before acting. Opening a sprint does not select a winner, start it or resume it. Check blockers or missing evidence first. For an interrupted change, review recovery under **Berkas proyek** when available.
- **Completed work:** open a completed sprint, read its outcome and press **N** to plan a [follow-up](workspace.md#plan-a-follow-up). It links to the old spec without inheriting checks. Press **A** in the sprint list for an independent plan. To revise an unfinished task instead, open its planned, active or paused sprint. Replacing its brief clears its previous check.

## Sprint tasks and visual direction

Choose **+ Tambah tugas** while planning to add another title, kind, brief and criteria. Press **Enter** on an ordinary field to review the plan. In a saved sprint press **T** to open the ordered list. Open a task to inspect its brief, edit it, change its position or confirm deletion. Accepted tasks stay in the history. See [task limits and evidence](workspace.md#manage-tasks).

If a sprint is waiting at **Referensi**, open **Pilih arah desain**. Choose **Ubah bagian visual** to mark several surfaces with Space and save with **S**. Clear all marks only for nonvisual work. Otherwise choose **Gunakan referensi**, **Desain dari nol** or **Gunakan desain yang sudah ada**. The last choice takes a Figma file URL. All visual paths retain sample and final review.

**G** opens the shared gallery. Move with ↑/↓ to preview the highlighted image, **/** to filter, **Enter** to choose its use. **P** expands an image to the terminal window. Browse with ↑/↓ and press **Esc** or **P** to return to the highlighted image. Repeat for more images or uses. The first choice for each surface is primary. Press **S** to review, then confirm saving or replacing the listed pins. **Lanjut ke desain** is separate. **L** inside the gallery opens local imports and private storage settings.

Direct Ghostty and Kitty sessions show high-resolution images using the Kitty graphics protocol. Other terminals and multiplexers use colored blocks, or a luminance preview with `NO_COLOR` or an ASCII locale.

## Learn

Press **L** on Beranda for **Panduan** or search for `learn` or `panduan`. **Apa langkah saya sekarang?** opens the same destination as the recommendation. Pick another question with **↑ / ↓**. **Tab** shows the full example. Return to the list and press **Enter** to open the tool without changing files. **Esc** returns to the question.

Try **Bagaimana cara menguji ide?** Choose **Saya sudah tahu masalahnya**, describe it, press **Enter**, then enter who you can reach. To print without the TUI, use `biner discover --mode no-idea --reach 'People I can interview this week'`. On **Cari atau uji ide**, **E** edits saved preferences and **L** opens **Pustaka prompt** instead of Panduan.

**M** opens **Peta alur**, from **Cari masalah** through **Rencanakan lanjutan**. Each step shows its purpose, prerequisites and Enter destination. **Jika visual** means conditional before a sprint is selected. **Dilewati** marks design steps skipped by a nonvisual sprint. Release planning is optional for local closure. Opening a step never advances it.

## Keys

| Key | Action |
| --- | --- |
| ↑ / ↓, Enter | Move and open the selected action. Click a menu row to open it or scroll with the wheel. |
| Tab | Toggle full details and the action list. On a preview, **Enter** also opens the list before selecting an operation. In a form, move to the next field. |
| Space | Cycle a choice or toggle a selected optional rule. |
| ← / →, Enter | Choose **Batal** (default) or **Terapkan** / **Ganti folder**, then confirm. Scroll the proposed change with ↑ / ↓. Confirmation requires the keyboard. |
| PgUp / PgDn | Scroll details or move through a compact action list. |
| / or Ctrl+K | Search **Semua alat** by label or command, such as `refs` or `sprint list`. The rule and reference libraries use / for their own filters; Ctrl+K still searches all actions. |
| ? | Show local shortcuts, working directory and resolved root. |
| Esc / H / Ctrl+C | Cancel or go back / return to Beranda / exit. Esc on the Beranda list exits. Forms and search treat shortcut letters as text. |
| W | Preview a path and its root, then explicitly switch this session only. |
| L / M / I | On Beranda, open **Panduan** / **Peta alur** / **Semua sprint**. |
| R / O / Q | Open **Pustaka aturan** / **Konteks OMP** / **Standar visual**. |
| A / E / S | Add an item, edit it or save a preset where offered. In a discovery prompt, S saves a printable file. |
| D / P | Choose reference storage / preview selected images or a study where offered. |
| C / J | Copy the available prompt or reading plan / inspect the original JSON. |
| Ctrl+R | Reload the current workspace and refresh a navigable page. |

Search is a local filter, not a shell. Unavailable actions explain why they cannot run. Esc closes search without moving focus. Canceling a confirmation keeps form input. A stale revision or branch change requires reopening the action against the latest workspace.

## Common journeys

- **Initialize or adopt:** choose **Siapkan proyek** or **Tinjau proyek yang ada**. Select **Siapkan folder ini**, choose a platform and optional name, then inspect the files. For existing documents, preview adoption or a HANDOFF import. Check the owner decision and conflict choices before applying. For a legacy migration, inspect the mapping and approval digest; the originals stay intact. After setup press **I** and **A** to plan. On a sprint, **/** also finds pause, block, task files and revisions when applicable.
- **Start and implement:** review the planned sprint and confirm its start. Open the current task and choose **Mulai tugas**. Check **Konteks OMP** for authorization. C there copies the reading plan; C on a generated prompt copies the prompt. Neither starts OMP. You can also work and verify without OMP.
- **Verify:** run the check outside Biner. Choose **Catat hasil pengujian** and enter the actual command, exit code, project-relative evidence file and observed outcome. Biner records the run; it does not execute the entered command. A failed check stays failed even when saved. Fix the problem, rerun the check and record fresh evidence. **Lulus saat dicatat** is not **Diterima**: review and accept a passing task separately. After all tasks are accepted, run and record sprint-wide QA, review the result and close locally with an outcome. Closing never deploys, submits or uploads anything.
- **Edit rules or prompts:** press E where offered. `VISUAL` takes precedence over `EDITOR`; set it to an executable path, not a shell command line. Biner restores normal terminal input before opening the editor and reloads the workspace afterward. Rule edits use CLI validation. O and J show live rule decisions and handoff context.
- **Reference and study previews:** press P where shown to open selected images or export and open a before/after study. If no viewer is available, inspect the reported local paths. Switching storage and viewing an image never upload content. A practice review cannot satisfy release checks.

## Display and compatibility

The compact header shows the current sprint and goal when space allows, even while browsing another stage. It follows `biner next`, not the cursor. The goal comes from `## Goal` in `SPEC.md` or a migrated spec's main heading. Guided choices include descriptions; narrow windows prioritize the selected choice. Other lists can show details alongside at 84 content columns. The minimum is 24×8.

The display is static, with a dark background in color terminals. Use `NO_COLOR=1` for monochrome or `TERM=dumb` for ASCII controls and a plain wordmark. Earlier builds may show English labels or different recommendations. Learn first appeared in 0.26.0 and mouse navigation in 0.28.0. On older builds, check command help and use `biner next --json` and `biner sprint list` for recorded progress.
