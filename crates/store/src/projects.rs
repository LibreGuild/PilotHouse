//! Workspaces (called projects in the code): a primary folder, more
//! folders added to it, or none at all.
//!
//! The primary folder (`path`) is where agents work and what the Git,
//! terminal and run tools start from; the other folders are added roots
//! (shown in Files, given to agents as extra directories, each with its own
//! Git tab). A workspace without folders works in a private scratch folder
//! in PilotHouse's data folder, so chat, the browser and devices still work.
//!
//! The same table holds kinds of space that are not workspaces (see
//! [`ProjectKind`]): the *Chats* space, for chats that belong to no
//! workspace; one space per GitHub repository the GitHub view works in
//! (its managed clone); and one per deck of slides (its artifact's folder).
//! They give those chats everything a workspace's chats have
//! (agents, checkpoints, usage) without showing up as workspaces.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rusqlite::{OptionalExtension as _, Row, params};
use serde::{Deserialize, Serialize};

use crate::{Store, now_millis};

pub type ProjectId = i64;

/// What a row of `projects` is (its `kind` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    /// A workspace with a primary folder.
    Folder,
    /// A workspace without folders, working in a scratch folder.
    Empty,
    /// A GitHub repository's managed clone, used by the GitHub view.
    GitHub,
    /// A deck of slides (its artifact's folder): the deck's chats. Named
    /// `presentation` in the database, as it was before decks were
    /// artifacts.
    Presentation,
}

impl ProjectKind {
    fn from_column(kind: &str) -> Self {
        match kind {
            "empty" => Self::Empty,
            "github" => Self::GitHub,
            "presentation" => Self::Presentation,
            _ => Self::Folder,
        }
    }
}

/// A workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// The primary folder, or the scratch folder of a workspace without
    /// folders.
    pub path: PathBuf,
    pub last_opened_at: i64,
    /// The folders added after the primary one, in order.
    pub extra_folders: Vec<PathBuf>,
    /// No folders: `path` is a scratch folder.
    pub empty: bool,
    pub kind: ProjectKind,
    /// The colour the user chose (an index into the UI's palette); `None`
    /// means one picked from the id, see [`Project::shade`].
    pub color: Option<u8>,
}

/// Per-project layout restored when the project is reopened.
///
/// Unknown fields are ignored and missing ones take their defaults, so the
/// shape can grow without a migration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectUiState {
    /// The tool that was open (`changes`, `terminal`, `browser`, …).
    pub context_tab: Option<String>,
    /// Whether the context panel was visible.
    pub context_panel_open: Option<bool>,
    /// The chat session that was selected.
    pub session_id: Option<i64>,
    /// Files open in the viewer, relative to the project root.
    pub open_files: Vec<String>,
    /// The file that was focused in the viewer.
    pub active_file: Option<String>,
    /// The chat was folded away for the result pane to have the screen.
    pub chat_folded: Option<bool>,
    /// The folders' tree showed beside the editor.
    pub tree_open: Option<bool>,
    /// The chat's share of the window's width (0 to 1), once the line
    /// between it and the result pane was dragged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_share: Option<f32>,
    /// What Preview showed last: `browser` or `devices`.
    pub preview: Option<String>,
    /// The chats whose tab over the chat was closed: they are in *Past
    /// chats* still, and get their tab back when they are opened again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closed_tabs: Vec<i64>,
    /// The other tools opened in the result pane (`runs`, `tests`, …),
    /// which keep their name over it until it is closed, in the order
    /// they were opened.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub result_tabs: Vec<String>,
    /// The names over the result pane that were closed (`changes`,
    /// `preview`, `terminal`, `files`): they are under *More* until opened
    /// again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_tabs: Vec<String>,
}

impl Project {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let kind = ProjectKind::from_column(&row.get::<_, String>("kind")?);
        Ok(Self {
            id: row.get("id")?,
            name: row.get("name")?,
            path: PathBuf::from(row.get::<_, String>("path")?),
            last_opened_at: row.get("last_opened_at")?,
            extra_folders: Vec::new(),
            empty: kind == ProjectKind::Empty,
            kind,
            color: row.get("color")?,
        })
    }

    /// A workspace the user made (not the Chats space or a GitHub
    /// repository's).
    pub fn is_workspace(&self) -> bool {
        matches!(self.kind, ProjectKind::Folder | ProjectKind::Empty)
    }

    /// The workspace's colour as an index below `palette_len`: the chosen
    /// one, else one from the id (so neighbours differ).
    pub fn shade(&self, palette_len: usize) -> usize {
        let len = palette_len.max(1);
        match self.color {
            Some(color) => usize::from(color) % len,
            None => (self.id.unsigned_abs() as usize).wrapping_sub(1) % len,
        }
    }

    /// Every folder shown: the primary (or scratch) folder, then the others.
    pub fn roots(&self) -> Vec<PathBuf> {
        std::iter::once(self.path.clone())
            .chain(self.extra_folders.iter().cloned())
            .collect()
    }

    /// The folders the user added (no scratch folder).
    pub fn folders(&self) -> Vec<PathBuf> {
        if self.empty {
            self.extra_folders.clone()
        } else {
            self.roots()
        }
    }

    /// Whether `path` is one of the workspace's folders or inside one.
    pub fn contains(&self, path: &Path) -> bool {
        self.folders().iter().any(|folder| path.starts_with(folder))
    }
}

/// A new, private, empty folder under `root`.
fn new_scratch(root: &Path) -> Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let scratch = root.join(format!(
        "{}-{}",
        now_millis(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    crate::paths::ensure_private_dir(&scratch)?;
    Ok(crate::paths::canonical(&scratch)?)
}

impl Store {
    /// Reads a workspace's extra folders into it.
    fn with_folders(&self, mut project: Project) -> Result<Project> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT path FROM workspace_folders WHERE project_id = ?1 ORDER BY position, path",
        )?;
        project.extra_folders = statement
            .query_map(params![project.id], |row| {
                row.get::<_, String>(0).map(PathBuf::from)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(project)
    }

    /// A workspace without folders yet, named `name`; it works in a scratch
    /// folder of its own, made under `scratch_root` (the data folder's
    /// `workspaces/`, see [`crate::paths::scratch_root`]).
    pub fn create_empty_workspace(&self, name: &str, scratch_root: &Path) -> Result<Project> {
        let now = now_millis();
        let scratch = new_scratch(scratch_root)?;
        let id = {
            let conn = self.conn();
            let id = next_project_id(&conn)?;
            conn.execute(
                "INSERT INTO projects (id, name, path, created_at, last_opened_at, kind)
                 VALUES (?4, ?1, ?2, ?3, ?3, 'empty')",
                params![name, scratch.to_string_lossy(), now, id],
            )?;
            id
        };
        self.project(id)?.context("just created")
    }

    /// Adds a folder to a workspace. A workspace without folders makes it
    /// its primary folder (unless another workspace has it as its primary,
    /// in which case it is added beside the scratch folder).
    pub fn add_workspace_folder(&self, id: ProjectId, path: &Path) -> Result<Project> {
        let path = crate::paths::canonical(path)
            .with_context(|| format!("resolving {}", path.display()))?;
        if !path.is_dir() {
            bail!("{} is not a folder", path.display());
        }
        let project = self.project(id)?.context("no such workspace")?;
        if !project.is_workspace() {
            bail!("folders are added to workspaces only");
        }
        // It stays the place for chats that need no folder.
        if self.is_scratch(id) {
            bail!(
                "{} is for chats that need no folder: open the folder as a workspace of its own",
                project.name
            );
        }
        if project.roots().contains(&path) {
            return Ok(project);
        }
        let text = path.to_string_lossy().to_string();
        let taken: bool = self.conn().query_row(
            "SELECT count(*) > 0 FROM projects WHERE path = ?1",
            params![text],
            |row| row.get(0),
        )?;
        if project.empty && !taken {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| text.clone());
            // A workspace still called by its default name takes the folder's.
            let rename = project.name.starts_with("Workspace");
            self.conn().execute(
                "UPDATE projects SET path = ?2, kind = 'folder', name = CASE WHEN ?4 THEN ?3 ELSE name END
                 WHERE id = ?1",
                params![id, text, name, rename],
            )?;
        } else {
            self.conn().execute(
                "INSERT INTO workspace_folders (project_id, path, position)
                 VALUES (?1, ?2, (SELECT coalesce(max(position), 0) + 1 FROM workspace_folders WHERE project_id = ?1))",
                params![id, text],
            )?;
        }
        self.project(id)?.context("no such workspace")
    }

    /// Takes a folder out of a workspace (the folder on disk is untouched).
    /// Removing the primary folder makes the next one primary, or leaves
    /// the workspace without folders.
    pub fn remove_workspace_folder(
        &self,
        id: ProjectId,
        path: &Path,
        scratch_root: &Path,
    ) -> Result<Project> {
        let project = self.project(id)?.context("no such workspace")?;
        let text = path.to_string_lossy().to_string();
        if project.path == path && !project.empty {
            match project.extra_folders.first() {
                Some(next) => {
                    let next = next.to_string_lossy().to_string();
                    // Both or neither: a failed move (that folder is
                    // another workspace's own) must not lose it from this one.
                    let mut conn = self.conn();
                    let transaction = conn.transaction()?;
                    transaction.execute(
                        "DELETE FROM workspace_folders WHERE project_id = ?1 AND path = ?2",
                        params![id, next],
                    )?;
                    transaction
                        .execute(
                            "UPDATE projects SET path = ?2 WHERE id = ?1",
                            params![id, next],
                        )
                        .context("that folder is another workspace's main folder")?;
                    transaction.commit()?;
                }
                None => {
                    let scratch = new_scratch(scratch_root)?;
                    self.conn().execute(
                        "UPDATE projects SET path = ?2, kind = 'empty' WHERE id = ?1",
                        params![id, scratch.to_string_lossy()],
                    )?;
                }
            }
        } else {
            self.conn().execute(
                "DELETE FROM workspace_folders WHERE project_id = ?1 AND path = ?2",
                params![id, text],
            )?;
        }
        self.project(id)?.context("no such workspace")
    }

    /// Makes `path`, one of the workspace's other folders, its primary one
    /// (where agents and terminals start); the old primary takes its place.
    pub fn make_primary_folder(&self, id: ProjectId, path: &Path) -> Result<Project> {
        let project = self.project(id)?.context("no such workspace")?;
        if !project.extra_folders.iter().any(|folder| folder == path) {
            bail!(
                "{} is not one of this workspace's other folders",
                path.display()
            );
        }
        if project.empty {
            bail!("a workspace without folders has no primary folder to swap");
        }
        if self
            .projects()?
            .iter()
            .any(|other| other.id != id && other.path == path)
        {
            bail!(
                "{} is another workspace's primary folder, so it cannot be this one's too",
                path.display()
            );
        }
        let (new, old) = (
            path.to_string_lossy().to_string(),
            project.path.to_string_lossy().to_string(),
        );
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // The old primary takes the new one's place in the order.
        let position: i64 = tx.query_row(
            "SELECT position FROM workspace_folders WHERE project_id = ?1 AND path = ?2",
            params![id, new],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM workspace_folders WHERE project_id = ?1 AND path = ?2",
            params![id, new],
        )?;
        tx.execute(
            "UPDATE projects SET path = ?2 WHERE id = ?1",
            params![id, new],
        )?;
        tx.execute(
            "INSERT INTO workspace_folders (project_id, path, position) VALUES (?1, ?2, ?3)",
            params![id, old, position],
        )?;
        tx.commit()?;
        drop(conn);
        self.project(id)?.context("no such workspace")
    }

    /// The workspaces that have `path` as one of their folders (or inside
    /// one), the deepest folder first, then the most recently opened.
    pub fn workspaces_containing(&self, path: &Path) -> Result<Vec<Project>> {
        let mut found: Vec<(usize, Project)> = self
            .projects()?
            .into_iter()
            .filter(Project::is_workspace)
            .filter_map(|project| {
                let depth = project
                    .folders()
                    .iter()
                    .filter(|folder| path.starts_with(folder))
                    .map(|folder| folder.as_os_str().len())
                    .max()?;
                Some((depth, project))
            })
            .collect();
        found.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.last_opened_at.cmp(&a.1.last_opened_at))
        });
        Ok(found.into_iter().map(|(_, project)| project).collect())
    }

    /// Registers `path` as a project, or returns the existing one for it.
    pub fn add_project(&self, path: &Path) -> Result<Project> {
        let path = crate::paths::canonical(path)
            .with_context(|| format!("resolving {}", path.display()))?;
        if !path.is_dir() {
            bail!("{} is not a folder", path.display());
        }
        let path_text = path.to_string_lossy().to_string();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path_text.clone());
        let now = now_millis();

        let conn = self.conn();
        let id = next_project_id(&conn)?;
        conn.execute(
            "INSERT INTO projects (id, name, path, created_at, last_opened_at)
             VALUES (?4, ?1, ?2, ?3, ?3)
             ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
            params![name, path_text, now, id],
        )?;
        let project = conn.query_row(
            "SELECT * FROM projects WHERE path = ?1",
            params![path_text],
            Project::from_row,
        )?;
        drop(conn);
        if !project.is_workspace() {
            bail!(
                "{} is {}'s own folder for the GitHub view",
                path.display(),
                ph_brand::NAME
            );
        }
        self.with_folders(project)
    }

    /// The space for chats outside any workspace, made (with a scratch
    /// folder under `scratch_root`) the first time.
    /// Makes again the scratch folders (of the Chats space and of
    /// workspaces without folders) that are gone from where they were
    /// recorded, as after the data folder moved: under the same name in
    /// `scratch_root`, so agents can start in them again. These folders
    /// belong to PilotHouse; a workspace's own folders are never touched.
    /// Returns how many were made again.
    pub fn heal_scratch_folders(&self, scratch_root: &Path) -> Result<usize> {
        let missing: Vec<(ProjectId, PathBuf)> = {
            let conn = self.conn();
            let mut statement =
                conn.prepare("SELECT id, path FROM projects WHERE kind = 'empty'")?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, ProjectId>(0)?, row.get::<_, String>(1)?))
                })?
                .filter_map(|row| row.ok())
                .map(|(id, path)| (id, PathBuf::from(path)))
                .filter(|(_, path)| {
                    !path.is_dir()
                        && path
                            .parent()
                            .and_then(Path::file_name)
                            .is_some_and(|parent| parent == "workspaces")
                })
                .collect()
        };
        let mut healed = 0;
        for (id, old) in missing {
            let Some(name) = old.file_name() else {
                continue;
            };
            let scratch = scratch_root.join(name);
            crate::paths::ensure_private_dir(&scratch)?;
            let scratch = crate::paths::canonical(&scratch)?;
            self.conn().execute(
                "UPDATE projects SET path = ?2 WHERE id = ?1",
                params![id, scratch.to_string_lossy()],
            )?;
            tracing::info!(
                "scratch folder {} made again at {}",
                old.display(),
                scratch.display()
            );
            healed += 1;
        }
        Ok(healed)
    }

    /// The workspace for chats that need no folder ("Chats"): the one
    /// noted as that, made when there is none yet. It is always there: it
    /// is where a chat with no place of its own goes (a quick chat, the
    /// first chat of a first start, a new task without a folder), and what
    /// such chats are found under afterwards. So it is not removed
    /// ([`Self::remove_project`] refuses) and takes no folders
    /// ([`Self::add_workspace_folder`] refuses): its chats would lose their
    /// place, or it would stop being the place without one. It is renamed
    /// and coloured like any workspace.
    ///
    /// It was a space of its own kind beside the workspaces ("Chats"),
    /// which made two sorts of place to learn for one sort of thing.
    pub fn scratch_workspace(&self, scratch_root: &Path) -> Result<Project> {
        if let Some(project) = self.scratch()? {
            return Ok(project);
        }
        let project = self.create_empty_workspace("Chats", scratch_root)?;
        self.set_setting(SCRATCH, &project.id)?;
        Ok(project)
    }

    /// The workspace noted as the one for chats that need no folder, while
    /// it is one without folders (one given folders by an earlier version
    /// is an ordinary workspace now).
    fn scratch(&self) -> Result<Option<Project>> {
        let noted: ProjectId = self.setting(SCRATCH);
        if noted == 0 {
            return Ok(None);
        }
        Ok(self
            .project(noted)?
            .filter(|project| project.empty && project.extra_folders.is_empty()))
    }

    /// Whether `id` is the workspace for chats that need no folder.
    pub fn is_scratch(&self, id: ProjectId) -> bool {
        matches!(self.scratch(), Ok(Some(project)) if project.id == id)
    }

    /// The space of the GitHub repository whose managed clone is `clone`
    /// (an existing folder), named `name` (`owner/repo`); made the first
    /// time.
    pub fn github_space(&self, name: &str, clone: &Path) -> Result<Project> {
        let clone = crate::paths::canonical(clone)
            .with_context(|| format!("resolving {}", clone.display()))?;
        let text = clone.to_string_lossy().to_string();
        let conn = self.conn();
        let existing = conn
            .query_row(
                "SELECT * FROM projects WHERE path = ?1",
                params![text],
                Project::from_row,
            )
            .optional()?;
        let project = match existing {
            Some(project) if project.kind == ProjectKind::GitHub => project,
            Some(_) => bail!("{} is a workspace's folder", clone.display()),
            None => {
                let id = next_project_id(&conn)?;
                let now = now_millis();
                conn.execute(
                    "INSERT INTO projects (id, name, path, created_at, last_opened_at, kind)
                     VALUES (?1, ?2, ?3, ?4, ?4, 'github')",
                    params![id, name, text, now],
                )?;
                conn.query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    params![id],
                    Project::from_row,
                )?
            }
        };
        drop(conn);
        self.with_folders(project)
    }

    /// The space of the presentation whose folder is `folder` (an existing
    /// folder), named `name`; made the first time, renamed when the
    /// presentation was.
    pub fn presentation_space(&self, name: &str, folder: &Path) -> Result<Project> {
        let folder = crate::paths::canonical(folder)
            .with_context(|| format!("resolving {}", folder.display()))?;
        let text = folder.to_string_lossy().to_string();
        let conn = self.conn();
        let existing = conn
            .query_row(
                "SELECT * FROM projects WHERE path = ?1",
                params![text],
                Project::from_row,
            )
            .optional()?;
        let now = now_millis();
        let project = match existing {
            Some(project) if project.kind == ProjectKind::Presentation => {
                conn.execute(
                    "UPDATE projects SET name = ?2, last_opened_at = ?3 WHERE id = ?1",
                    params![project.id, name, now],
                )?;
                Project {
                    name: name.to_string(),
                    last_opened_at: now,
                    ..project
                }
            }
            Some(_) => bail!("{} is a workspace's folder", folder.display()),
            None => {
                let id = next_project_id(&conn)?;
                conn.execute(
                    "INSERT INTO projects (id, name, path, created_at, last_opened_at, kind)
                     VALUES (?1, ?2, ?3, ?4, ?4, 'presentation')",
                    params![id, name, text, now],
                )?;
                conn.query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    params![id],
                    Project::from_row,
                )?
            }
        };
        drop(conn);
        self.with_folders(project)
    }

    /// The space of the presentation whose folder is `folder`, if one was
    /// made (see [`Self::presentation_space`]).
    pub fn presentation_space_at(&self, folder: &Path) -> Result<Option<Project>> {
        let Ok(folder) = crate::paths::canonical(folder) else {
            return Ok(None);
        };
        let project = self
            .conn()
            .query_row(
                "SELECT * FROM projects WHERE path = ?1 AND kind = 'presentation'",
                params![folder.to_string_lossy()],
                Project::from_row,
            )
            .optional()?;
        Ok(project)
    }

    /// The GitHub repository space whose managed clone is `clone`, if made.
    pub fn github_space_at(&self, clone: &Path) -> Result<Option<Project>> {
        let Ok(clone) = crate::paths::canonical(clone) else {
            return Ok(None);
        };
        let project = self
            .conn()
            .query_row(
                "SELECT * FROM projects WHERE path = ?1 AND kind = 'github'",
                params![clone.to_string_lossy()],
                Project::from_row,
            )
            .optional()?;
        Ok(project)
    }

    /// Every row: workspaces, the Chats space and GitHub repositories'
    /// spaces (see [`Project::is_workspace`]), most recently opened first.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn();
        let mut statement =
            conn.prepare("SELECT * FROM projects ORDER BY last_opened_at DESC, id DESC")?;
        let projects = statement
            .query_map([], Project::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(conn);
        projects
            .into_iter()
            .map(|project| self.with_folders(project))
            .collect()
    }

    pub fn project(&self, id: ProjectId) -> Result<Option<Project>> {
        let project = self
            .conn()
            .query_row(
                "SELECT * FROM projects WHERE id = ?1",
                params![id],
                Project::from_row,
            )
            .optional()?;
        project
            .map(|project| self.with_folders(project))
            .transpose()
    }

    pub fn touch_project(&self, id: ProjectId) -> Result<()> {
        self.conn().execute(
            "UPDATE projects SET last_opened_at = ?2 WHERE id = ?1",
            params![id, now_millis()],
        )?;
        Ok(())
    }

    /// The presentation whose folder was `from` is in `to` now (it was
    /// renamed): its space, with its chats, goes with it. Nothing happens
    /// when there is no such space yet.
    pub fn move_presentation_space(&self, from: &Path, to: &Path) -> Result<()> {
        let to =
            crate::paths::canonical(to).with_context(|| format!("resolving {}", to.display()))?;
        // `from` is gone by now: its own name under what its parent
        // resolves to, as it was when its space was made.
        let from = match (from.parent(), from.file_name()) {
            (Some(parent), Some(name)) => crate::paths::canonical(parent)
                .map(|parent| parent.join(name))
                .unwrap_or_else(|_| from.to_path_buf()),
            _ => from.to_path_buf(),
        };
        self.conn().execute(
            "UPDATE projects SET path = ?2 WHERE path = ?1 AND kind = 'presentation'",
            params![from.to_string_lossy(), to.to_string_lossy()],
        )?;
        Ok(())
    }

    pub fn rename_project(&self, id: ProjectId, name: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE projects SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    /// Sets the workspace's colour (`None`: the one from its id).
    pub fn set_project_color(&self, id: ProjectId, color: Option<u8>) -> Result<()> {
        self.conn().execute(
            "UPDATE projects SET color = ?2 WHERE id = ?1",
            params![id, color],
        )?;
        Ok(())
    }

    /// Removes the project from PilotHouse. The folder on disk is untouched.
    /// Its id is never given to another (see [`next_project_id`]).
    pub fn remove_project(&self, id: ProjectId) -> Result<()> {
        // Its chats would have nowhere to be found (and removing a
        // workspace removes its chats).
        if self.is_scratch(id) {
            bail!("the workspace for chats that need no folder stays: delete its chats one by one");
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE
             SET value = max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
            params![LAST_REMOVED, id.to_string()],
        )?;
        tx.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        tx.commit()?;
        drop(conn);
        self.forget_setting(LAST_REMOVED);
        Ok(())
    }

    pub fn project_ui_state(&self, id: ProjectId) -> Result<ProjectUiState> {
        let raw: Option<String> = self
            .conn()
            .query_row(
                "SELECT ui_state FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        // A corrupt layout must never stop a project from opening.
        Ok(raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    pub fn save_project_ui_state(&self, id: ProjectId, state: &ProjectUiState) -> Result<()> {
        let raw = serde_json::to_string(state)?;
        self.conn().execute(
            "UPDATE projects SET ui_state = ?2 WHERE id = ?1",
            params![id, raw],
        )?;
        Ok(())
    }
}

/// The id of the workspace for chats that need no folder.
const SCRATCH: &str = "workspace.scratch";

/// The highest id a removed workspace had.
const LAST_REMOVED: &str = "projects.last_removed_id";

/// The id for a new workspace: above every workspace's, removed ones too.
/// SQLite would reuse a removed last id, and what is kept by id (a browser
/// profile with its logins, test baselines, settings) would pass to the
/// new workspace.
fn next_project_id(conn: &rusqlite::Connection) -> rusqlite::Result<ProjectId> {
    conn.query_row(
        "SELECT max(
            coalesce((SELECT max(id) FROM projects), 0),
            coalesce((SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?1), 0)
         ) + 1",
        params![LAST_REMOVED],
        |row| row.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ph-store-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scratch_folders_come_back_after_the_data_folder_moves() {
        let store = Store::open_in_memory().unwrap();
        let old_root = temp_folder("old-scratch").join("workspaces");
        let chats = store.scratch_workspace(&old_root).unwrap();
        let empty = store
            .create_empty_workspace("Workspace 1", &old_root)
            .unwrap();
        let mine = temp_folder("a-real-folder");
        let folder = store.add_project(&mine).unwrap();
        std::fs::remove_dir_all(&old_root).unwrap();
        std::fs::remove_dir_all(&mine).unwrap();

        let new_root = temp_folder("new-scratch").join("workspaces");
        assert_eq!(store.heal_scratch_folders(&new_root).unwrap(), 2);
        for id in [chats.id, empty.id] {
            let project = store.project(id).unwrap().unwrap();
            assert!(
                project.path.is_dir()
                    && project
                        .path
                        .starts_with(crate::paths::canonical(&new_root).unwrap())
            );
        }
        // A workspace's own folder is never made up.
        let folder = store.project(folder.id).unwrap().unwrap();
        assert!(!folder.path.exists());
        assert_eq!(store.heal_scratch_folders(&new_root).unwrap(), 0);
    }

    #[test]
    fn a_removed_workspace_id_is_never_reused() {
        let store = Store::open_in_memory().unwrap();
        let (a, b) = (temp_folder("reuse-a"), temp_folder("reuse-b"));
        let first = store.add_project(&a).unwrap();
        store.remove_project(first.id).unwrap();
        let second = store.add_project(&b).unwrap();
        assert!(second.id > first.id);
        let empty = store
            .create_empty_workspace("Scratch", &temp_folder("reuse-scratch"))
            .unwrap();
        assert!(empty.id > second.id);
        // Adding a folder again keeps its workspace.
        assert_eq!(store.add_project(&b).unwrap().id, second.id);
    }

    #[test]
    fn adding_the_same_folder_twice_returns_one_project() {
        let store = Store::open_in_memory().unwrap();
        let folder = temp_folder("dup");
        let first = store.add_project(&folder).unwrap();
        let second = store.add_project(&folder).unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(store.projects().unwrap().len(), 1);
    }

    #[test]
    fn workspaces_keep_a_colour() {
        let store = Store::open_in_memory().unwrap();
        let first = store.add_project(&temp_folder("colour-a")).unwrap();
        let second = store.add_project(&temp_folder("colour-b")).unwrap();
        assert_ne!(first.shade(10), second.shade(10), "neighbours differ");
        store.set_project_color(first.id, Some(13)).unwrap();
        let first = store.project(first.id).unwrap().unwrap();
        assert_eq!(first.color, Some(13));
        assert_eq!(first.shade(10), 3, "wraps into the palette");
        store.set_project_color(first.id, None).unwrap();
        assert_eq!(store.project(first.id).unwrap().unwrap().color, None);
    }

    #[test]
    fn workspaces_gain_and_lose_folders() {
        let store = Store::open_in_memory().unwrap();
        let client = temp_folder("ws-client");
        let server = temp_folder("ws-server");

        let empty = store
            .create_empty_workspace("Workspace 1", &temp_folder("ws-scratch"))
            .unwrap();
        assert!(empty.empty && empty.path.is_dir());
        assert!(empty.folders().is_empty());

        // The first folder becomes the primary one and names the workspace.
        let ws = store.add_workspace_folder(empty.id, &client).unwrap();
        assert!(!ws.empty);
        assert_eq!(ws.path, crate::paths::canonical(&client).unwrap());
        assert_eq!(ws.name, ws.path.file_name().unwrap().to_string_lossy());
        let ws = store.add_workspace_folder(ws.id, &server).unwrap();
        assert_eq!(ws.roots().len(), 2);
        assert_eq!(
            store
                .add_workspace_folder(ws.id, &server)
                .unwrap()
                .roots()
                .len(),
            2,
            "no duplicates"
        );
        assert!(ws.contains(&crate::paths::canonical(&server).unwrap().join("src")));
        assert_eq!(
            store
                .workspaces_containing(&crate::paths::canonical(&server).unwrap())
                .unwrap()[0]
                .id,
            ws.id
        );

        // Removing the primary promotes the next; removing the last leaves none.
        let ws = store
            .remove_workspace_folder(ws.id, &ws.path.clone(), &temp_folder("ws-scratch"))
            .unwrap();
        assert_eq!(ws.path, crate::paths::canonical(&server).unwrap());
        assert!(ws.extra_folders.is_empty());
        let ws = store
            .remove_workspace_folder(ws.id, &ws.path.clone(), &temp_folder("ws-scratch"))
            .unwrap();
        assert!(ws.empty && ws.folders().is_empty());
        assert!(
            client.is_dir() && server.is_dir(),
            "folders on disk are untouched"
        );
    }

    #[test]
    fn a_folder_that_is_another_workspace_is_added_beside() {
        let store = Store::open_in_memory().unwrap();
        let shared = temp_folder("ws-shared");
        store.add_project(&shared).unwrap();
        let empty = store
            .create_empty_workspace("Workspace 2", &temp_folder("ws-scratch"))
            .unwrap();
        let ws = store.add_workspace_folder(empty.id, &shared).unwrap();
        assert!(
            ws.empty,
            "the other workspace keeps it as its primary folder"
        );
        assert_eq!(
            ws.folders(),
            vec![crate::paths::canonical(&shared).unwrap()]
        );
    }

    #[test]
    fn another_folder_can_become_the_primary_one() {
        let store = Store::open_in_memory().unwrap();
        let (client, server) = (temp_folder("mp-client"), temp_folder("mp-server"));
        let ws = store.add_project(&client).unwrap();
        let ws = store.add_workspace_folder(ws.id, &server).unwrap();
        let server = crate::paths::canonical(&server).unwrap();
        let client = crate::paths::canonical(&client).unwrap();
        let swapped = store.make_primary_folder(ws.id, &server).unwrap();
        assert_eq!(swapped.path, server);
        assert_eq!(swapped.extra_folders, vec![client.clone()]);
        assert!(
            store.make_primary_folder(ws.id, &server).is_err(),
            "already primary"
        );
        let other = store.add_project(&temp_folder("mp-other")).unwrap();
        let ws = store.add_workspace_folder(swapped.id, &other.path).unwrap();
        assert!(
            store.make_primary_folder(ws.id, &other.path).is_err() || ws.extra_folders.is_empty(),
            "another workspace's primary folder stays its own"
        );
    }

    #[test]
    fn ui_state_round_trips_and_tolerates_garbage() {
        let store = Store::open_in_memory().unwrap();
        let project = store.add_project(&temp_folder("ui")).unwrap();
        assert_eq!(
            store.project_ui_state(project.id).unwrap(),
            ProjectUiState::default()
        );

        let state = ProjectUiState {
            context_tab: Some("changes".into()),
            open_files: vec!["src/main.rs".into()],
            ..Default::default()
        };
        store.save_project_ui_state(project.id, &state).unwrap();
        assert_eq!(store.project_ui_state(project.id).unwrap(), state);

        store
            .conn()
            .execute(
                "UPDATE projects SET ui_state = 'not json' WHERE id = ?1",
                params![project.id],
            )
            .unwrap();
        assert_eq!(
            store.project_ui_state(project.id).unwrap(),
            ProjectUiState::default()
        );
    }

    #[test]
    fn scratch_is_a_workspace_and_github_spaces_are_not() {
        let store = Store::open_in_memory().unwrap();
        let root = temp_folder("kinds-scratch");
        let scratch = store.scratch_workspace(&root).unwrap();
        assert_eq!(scratch.kind, ProjectKind::Empty);
        assert_eq!(scratch.name, "Chats");
        assert!(scratch.empty && scratch.is_workspace());
        // Asked again, the same one.
        assert_eq!(store.scratch_workspace(&root).unwrap().id, scratch.id);
        // It takes no folders and is not removed: the chats that need no
        // folder keep their place.
        assert!(store.is_scratch(scratch.id));
        assert!(
            store
                .add_workspace_folder(scratch.id, &temp_folder("kinds-x"))
                .is_err()
        );
        assert!(store.remove_project(scratch.id).is_err());
        assert_eq!(store.scratch_workspace(&root).unwrap().id, scratch.id);
        // Any other workspace without folders is none of that.
        let other = store.create_empty_workspace("Notes", &root).unwrap();
        assert!(!store.is_scratch(other.id));
        store.remove_project(other.id).unwrap();

        let clone = temp_folder("kinds-clone");
        let repo = store.github_space("acme/app", &clone).unwrap();
        assert_eq!(repo.kind, ProjectKind::GitHub);
        assert_eq!(repo.name, "acme/app");
        assert_eq!(store.github_space("acme/app", &clone).unwrap().id, repo.id);
        assert_eq!(
            store.github_space_at(&clone).unwrap().map(|p| p.id),
            Some(repo.id)
        );
        // Its folder is not offered as a workspace, nor found as one.
        assert!(store.add_project(&clone).is_err());
        assert!(
            store
                .workspaces_containing(&clone.join("src"))
                .unwrap()
                .is_empty()
        );

        let folder = store.add_project(&temp_folder("kinds-folder")).unwrap();
        assert!(folder.is_workspace() && folder.kind == ProjectKind::Folder);
        assert!(store.github_space("x/y", &folder.path).is_err());

        let deck = temp_folder("kinds-deck");
        let slides = store.presentation_space("Q3 review", &deck).unwrap();
        assert_eq!(slides.kind, ProjectKind::Presentation);
        assert!(!slides.is_workspace());
        // Again, the same one, renamed when the presentation was.
        let again = store.presentation_space("Q3 board review", &deck).unwrap();
        assert_eq!(again.id, slides.id);
        assert_eq!(again.name, "Q3 board review");
        assert!(store.add_project(&deck).is_err());
        assert!(store.presentation_space("x", &folder.path).is_err());
    }

    #[test]
    fn adding_a_file_is_rejected() {
        let store = Store::open_in_memory().unwrap();
        let file = temp_folder("file").join("note.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(store.add_project(&file).is_err());
    }
}
