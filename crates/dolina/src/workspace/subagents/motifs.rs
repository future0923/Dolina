//! Resolve marks once per dispatch. Saved keys stay valid if the palette is reordered.
use crate::{
    assets::TEAM_MARKS,
    crew::{Library, development::Progress},
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

fn preferred(key: &str) -> usize {
    let hash = Sha256::digest(key);
    u16::from_be_bytes([hash[0], hash[1]]) as usize % TEAM_MARKS.len()
}

fn slot(key: &str) -> Option<usize> {
    TEAM_MARKS.iter().position(|(name, _, _)| *name == key)
}

pub(super) fn path(progress: &Progress, index: usize) -> &'static str {
    let n = progress
        .motifs
        .get(index)
        .and_then(|key| slot(key))
        .unwrap_or_else(|| preferred(&progress.name(index)));
    TEAM_MARKS[n].1
}

#[derive(Default)]
pub(crate) struct Palette {
    roles: HashMap<String, usize>,
    members: HashMap<agent_core::ConversationId, usize>,
}

impl Palette {
    pub fn remember(&mut self, p: &Progress, index: usize, member: agent_core::ConversationId) {
        if let Some(n) = p.motifs.get(index).and_then(|key| slot(key)) {
            self.members.insert(member, n);
            if let Some(Some(role)) = p.roles.get(index) {
                self.roles.entry(role.id.clone()).or_insert(n);
            }
        }
    }

    // The role library is append-only. Resolve collisions in creation order,
    // independent of dispatch order, role edits and the current project filter.
    pub fn include_roles(&mut self, library: &Library) {
        let mut used = [false; TEAM_MARKS.len()];
        for &n in self.roles.values() {
            used[n] = true;
        }
        for role in &library.roles {
            if !self.roles.contains_key(&role.id) {
                let start = preferred(&role.id);
                let n = free_slot(start, |n| used[n]);
                used[n] = true;
                self.roles.insert(role.id.clone(), n);
            }
        }
    }

    pub fn assign(&self, p: &mut Progress) {
        let mut icons = (0..p.tasks.len())
            .map(|i| p.motifs.get(i).and_then(|key| slot(key)))
            .collect::<Vec<_>>();
        if let Some(key) = p
            .resumed
            .as_ref()
            .and_then(|id| id.parse::<agent_core::ConversationId>().ok())
            && let Some(first) = icons.first_mut()
            && first.is_none()
        {
            *first = self.members.get(&key).copied();
        }
        // Resolve known roles before temporary members. Title order makes old
        // records without saved icons deterministic even on a hash collision.
        let mut pending = (0..icons.len())
            .filter(|&i| icons[i].is_none())
            .map(|i| {
                let role = p.roles.get(i).and_then(Option::as_ref);
                let key = role.map_or_else(|| p.name(i), |pin| pin.id.clone());
                (role.is_none(), key, i)
            })
            .collect::<Vec<_>>();
        pending.sort_unstable();
        for (temporary, key, i) in pending {
            let start = if temporary {
                preferred(&key)
            } else {
                self.roles
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| preferred(&key))
            };
            icons[i] = Some(free_slot(start, |n| icons.contains(&Some(n))));
        }
        p.motifs = icons
            .into_iter()
            .flatten()
            .map(|n| TEAM_MARKS[n].0.to_owned())
            .collect();
    }
}

fn free_slot(start: usize, used: impl Fn(usize) -> bool) -> usize {
    (0..TEAM_MARKS.len())
        .map(|i| (start + i) % TEAM_MARKS.len())
        .find(|&n| !used(n))
        .unwrap_or(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::{Pin, Role};

    #[test]
    fn all_icons_are_distinct_embedded_assets() {
        use gpui_kit::AssetSource;
        let mut unique = std::collections::HashSet::new();
        for &(name, path, svg) in TEAM_MARKS {
            assert_eq!(path, format!("agents/team-{name}.svg"));
            assert_eq!(
                crate::assets::Assets.load(path).unwrap().unwrap().as_ref(),
                svg
            );
            assert!(unique.insert(svg));
        }
        assert_eq!(unique.len(), 12);
    }

    #[test]
    fn roles_keep_their_icons_across_reordering_and_versions() {
        let mut library = Library::default();
        let mut palette = Palette::default();
        for i in 0..TEAM_MARKS.len() {
            library.roles.push(Role {
                id: format!("r{i}"),
                version: 1,
                ..Default::default()
            });
        }
        palette.include_roles(&library);
        assert_eq!(
            palette
                .roles
                .values()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            TEAM_MARKS.len()
        );
        let mut p = Progress {
            tasks: vec!["甲".into(), "乙".into()],
            roles: vec![Some(library.roles[0].pin()), Some(library.roles[1].pin())],
            ..Default::default()
        };
        palette.assign(&mut p);
        let first = p.motifs.clone();
        p.roles.reverse();
        p.roles[1] = Some(Pin {
            id: "r0".into(),
            version: 2,
        });
        p.motifs.clear();
        palette.assign(&mut p);
        assert_eq!(p.motifs, first.into_iter().rev().collect::<Vec<_>>());
    }

    #[test]
    fn collision_reordering_addition_and_history_replay() {
        let mut palette = Palette::default();
        let clash = (1..)
            .map(|i| format!("成员{i}"))
            .find(|key| preferred(key) == preferred("分页"))
            .unwrap();
        let mut p = Progress {
            tasks: vec!["分页".into(), clash],
            ..Default::default()
        };
        let old_record = serde_json::to_string(&p).unwrap();
        assert!(!old_record.contains("motifs"));
        let mut old: Progress = serde_json::from_str(&old_record).unwrap();
        palette.assign(&mut p);
        old.tasks.reverse();
        palette.assign(&mut old);
        assert_ne!(p.motifs[0], p.motifs[1]);
        assert_eq!(old.motifs[0], p.motifs[1]);
        let original = p.motifs.clone();
        p.tasks.push("验证".into());
        palette.assign(&mut p);
        assert_eq!(p.motifs[..2], original);
        assert!(!original.contains(&p.motifs[2]));
        let replay: Progress = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        let id = agent_core::ConversationId::new_v4();
        palette.remember(&replay, 1, id);
        let mut resumed = Progress {
            tasks: vec!["新任务".into()],
            resumed: Some(id.to_string()),
            ..Default::default()
        };
        palette.assign(&mut resumed);
        assert_eq!(path(&resumed, 0), path(&p, 1));
    }
}
