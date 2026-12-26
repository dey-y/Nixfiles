use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneId {
    Primary,
    Secondary,
}

impl PaneId {
    pub fn other(self) -> Self {
        match self {
            Self::Primary => Self::Secondary,
            Self::Secondary => Self::Primary,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub id: u64,
    pub dir: PathBuf,
    pub history: Vec<PathBuf>,
    pub history_index: usize,
}

impl TabState {
    pub fn new(id: u64, dir: PathBuf) -> Self {
        Self {
            id,
            history: vec![dir.clone()],
            history_index: 0,
            dir,
        }
    }

    pub fn title(&self) -> String {
        tab_title_for_path(&self.dir)
    }

    pub fn navigate(&mut self, dir: PathBuf, push_history: bool) -> bool {
        let changed = self.dir != dir;
        if push_history {
            if self.history.is_empty() {
                self.history.push(dir.clone());
                self.history_index = 0;
            } else if self.history.get(self.history_index) != Some(&dir) {
                self.history.truncate(self.history_index + 1);
                self.history.push(dir.clone());
                self.history_index = self.history.len() - 1;
            }
        }
        self.dir = dir;
        changed
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub fn go_back(&mut self) -> Option<PathBuf> {
        if self.history_index == 0 {
            return None;
        }
        let target = self.history.get(self.history_index - 1).cloned()?;
        self.history_index -= 1;
        self.dir = target.clone();
        Some(target)
    }

    pub fn go_forward(&mut self) -> Option<PathBuf> {
        let target = self.history.get(self.history_index + 1).cloned()?;
        self.history_index += 1;
        self.dir = target.clone();
        Some(target)
    }
}

#[derive(Debug, Clone)]
pub struct PaneTabs {
    tabs: Vec<TabState>,
    active: usize,
    next_id: u64,
}

impl PaneTabs {
    pub fn new(initial_dir: PathBuf) -> Self {
        Self {
            tabs: vec![TabState::new(1, initial_dir)],
            active: 0,
            next_id: 2,
        }
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn show_tab_bar(&self) -> bool {
        self.tabs.len() > 1
    }

    pub fn active_tab(&self) -> &TabState {
        &self.tabs[self.active]
    }

    pub fn active_tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active]
    }

    pub fn open_tab(&mut self, dir: PathBuf) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let insert_at = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(insert_at, TabState::new(id, dir));
        self.active = insert_at;
        self.active
    }

    pub fn close_tab(&mut self, idx: usize) -> Option<usize> {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return None;
        }
        self.tabs.remove(idx);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if idx < self.active {
            self.active -= 1;
        }
        Some(self.active)
    }

    pub fn switch_to(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() || idx == self.active {
            return false;
        }
        self.active = idx;
        true
    }

    pub fn cycle(&mut self, delta: isize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let len = self.tabs.len() as isize;
        let next = (self.active as isize + delta).rem_euclid(len) as usize;
        self.switch_to(next)
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceTabs {
    primary: PaneTabs,
    secondary: Option<PaneTabs>,
    active_pane: PaneId,
}

impl WorkspaceTabs {
    pub fn new(initial_dir: PathBuf) -> Self {
        Self {
            primary: PaneTabs::new(initial_dir),
            secondary: None,
            active_pane: PaneId::Primary,
        }
    }

    pub fn is_split(&self) -> bool {
        self.secondary.is_some()
    }

    pub fn active_pane(&self) -> PaneId {
        self.active_pane
    }

    pub fn set_active_pane(&mut self, pane: PaneId) -> bool {
        if pane == PaneId::Secondary && self.secondary.is_none() {
            return false;
        }
        if self.active_pane == pane {
            return false;
        }
        self.active_pane = pane;
        true
    }

    pub fn open_split(&mut self) -> PathBuf {
        let dir = self.active_pane_tabs().active_tab().dir.clone();
        if self.secondary.is_none() {
            self.secondary = Some(PaneTabs::new(dir.clone()));
        }
        self.active_pane = PaneId::Secondary;
        dir
    }

    pub fn close_split(&mut self) -> bool {
        if self.secondary.take().is_some() {
            self.active_pane = PaneId::Primary;
            true
        } else {
            false
        }
    }

    pub fn pane(&self, pane: PaneId) -> &PaneTabs {
        match pane {
            PaneId::Primary => &self.primary,
            PaneId::Secondary => self.secondary.as_ref().unwrap_or(&self.primary),
        }
    }

    pub fn pane_mut(&mut self, pane: PaneId) -> &mut PaneTabs {
        match pane {
            PaneId::Primary => &mut self.primary,
            PaneId::Secondary => self.secondary.as_mut().unwrap_or(&mut self.primary),
        }
    }

    pub fn active_pane_tabs(&self) -> &PaneTabs {
        self.pane(self.active_pane)
    }
}

pub fn tab_title_for_path(path: &Path) -> String {
    if dirs::home_dir().as_deref() == Some(path) {
        return "Inicio".to_string();
    }
    if path == Path::new("/") {
        return "Raíz".to_string();
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_tabs_hide_bar_with_single_tab_and_manage_lifecycle() {
        let mut tabs = PaneTabs::new(PathBuf::from("/tmp/a"));
        assert!(!tabs.show_tab_bar());
        assert_eq!(tabs.len(), 1);
        assert!(tabs.close_tab(0).is_none());

        let idx = tabs.open_tab(PathBuf::from("/tmp/b"));
        assert_eq!(idx, 1);
        assert!(tabs.show_tab_bar());
        assert_eq!(tabs.active_tab().dir, PathBuf::from("/tmp/b"));

        assert!(tabs.cycle(1));
        assert_eq!(tabs.active_index(), 0);
        assert!(tabs.cycle(-1));
        assert_eq!(tabs.active_index(), 1);

        assert_eq!(tabs.close_tab(1), Some(0));
        assert!(!tabs.show_tab_bar());
        assert_eq!(tabs.active_tab().dir, PathBuf::from("/tmp/a"));
    }

    #[test]
    fn tab_history_navigates_back_and_forward_and_truncates_on_branch() {
        let mut tab = TabState::new(1, PathBuf::from("/a"));
        assert!(!tab.can_go_back());
        assert!(!tab.can_go_forward());

        assert!(tab.navigate(PathBuf::from("/b"), true));
        assert!(tab.navigate(PathBuf::from("/c"), true));
        assert!(tab.can_go_back());
        assert!(!tab.can_go_forward());

        assert_eq!(tab.go_back(), Some(PathBuf::from("/b")));
        assert!(tab.can_go_forward());
        assert_eq!(tab.go_forward(), Some(PathBuf::from("/c")));

        assert_eq!(tab.go_back(), Some(PathBuf::from("/b")));
        assert!(tab.navigate(PathBuf::from("/d"), true));
        assert!(!tab.can_go_forward());
        assert_eq!(tab.go_back(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn workspace_split_opens_switches_and_closes_cleanly() {
        let mut ws = WorkspaceTabs::new(PathBuf::from("/home/user/docs"));
        assert!(!ws.is_split());
        assert_eq!(ws.active_pane(), PaneId::Primary);
        assert!(!ws.set_active_pane(PaneId::Secondary));

        let split_dir = ws.open_split();
        assert_eq!(split_dir, PathBuf::from("/home/user/docs"));
        assert!(ws.is_split());
        assert_eq!(ws.active_pane(), PaneId::Secondary);

        assert!(ws.set_active_pane(ws.active_pane().other()));
        assert_eq!(ws.active_pane(), PaneId::Primary);

        assert!(ws.close_split());
        assert!(!ws.is_split());
        assert_eq!(ws.active_pane(), PaneId::Primary);
    }
}
