//! How the apps gather an account's agent conversations into projects: one for each folder of each host, whatever the
//! host's path syntax.

use std::collections::{HashMap, HashSet};

use pinnace_core::path::{clean_remote_path, remote_path_name, remote_path_short, remote_workspace_id};

/// What a conversation's project follows from.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ConversationPlace {
    pub device_id: String,
    pub cwd: Option<String>,
    /// Whether it waits for the person's answer.
    pub waiting: bool,
}

/// The conversations in one folder of one host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProjectGroup {
    /// The same as `remote_workspace_id` gives each of its conversations.
    pub id: String,
    /// The folder's name, with its parent's before it when the host has another project of that name. `None` for the
    /// conversations in no folder.
    pub name: Option<String>,
    /// Where its conversations stand in the list that was grouped, in that order.
    pub members: Vec<u32>,
}

/// Groups `conversations`, the newest first, into projects: those with a conversation waiting first, then the latest,
/// and the conversations in no folder last.
#[uniffi::export]
pub fn group_projects(conversations: Vec<ConversationPlace>) -> Vec<ProjectGroup> {
    let mut positions = HashMap::new();
    let mut groups = Vec::<ProjectGroup>::new();
    for (index, conversation) in (0u32..).zip(&conversations) {
        let id = remote_workspace_id(&conversation.device_id, conversation.cwd.as_deref());
        let position = *positions.entry(id.clone()).or_insert_with(|| {
            groups.push(ProjectGroup { id, name: None, members: Vec::new() });
            groups.len() - 1
        });
        groups[position].members.push(index);
    }

    // A project goes by the folder as its latest conversation spells it.
    let folder = |group: &ProjectGroup| {
        let latest = &conversations[group.members[0] as usize];
        let cwd = clean_remote_path(latest.cwd.as_deref()?)?;
        let leaf = remote_path_name(&cwd);
        (!leaf.is_empty()).then(|| (cwd, leaf.clone(), (latest.device_id.clone(), leaf.to_lowercase())))
    };
    let mut seen = HashSet::new();
    let shared: HashSet<_> =
        groups.iter().filter_map(folder).map(|(_, _, key)| key).filter(|key| !seen.insert(key.clone())).collect();
    for group in &mut groups {
        group.name = folder(group)
            .map(|(cwd, leaf, key)| if shared.contains(&key) { remote_path_short(&cwd, 2) } else { leaf });
    }

    // The groups stand by their latest conversation already, and the sort keeps that order among equals.
    groups.sort_by_key(|group| {
        (group.name.is_none(), !group.members.iter().any(|&member| conversations[member as usize].waiting))
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(device: &str, cwd: Option<&str>) -> ConversationPlace {
        ConversationPlace { device_id: device.into(), cwd: cwd.map(Into::into), waiting: false }
    }

    fn names(groups: &[ProjectGroup]) -> Vec<Option<&str>> {
        groups.iter().map(|group| group.name.as_deref()).collect()
    }

    #[test]
    fn a_folder_is_one_project_however_its_path_is_spelled() {
        let groups = group_projects(vec![
            at("pc", Some(r"C:\Work\App")),
            at("mac", Some("/Users/me/site/")),
            at("pc", Some(r"\\?\c:\work\app\")),
            at("mac", Some("/Users/me/site")),
        ]);
        assert_eq!(names(&groups), [Some("App"), Some("site")]);
        assert_eq!(groups[0].members, [0, 2]);
        assert_eq!(groups[1].members, [1, 3]);
        assert_eq!(groups[1].id, remote_workspace_id("mac", Some("/Users/me/site")));
    }

    #[test]
    fn one_path_on_two_hosts_is_two_projects_each_by_its_own_name() {
        let groups = group_projects(vec![at("a", Some("/srv/app")), at("b", Some("/srv/app"))]);
        assert_eq!(names(&groups), [Some("app"), Some("app")]);
    }

    #[test]
    fn folders_of_one_name_on_one_host_show_their_parents() {
        let groups = group_projects(vec![
            at("mac", Some("/work/one/App")),
            at("mac", Some("/work/two/app")),
            at("mac", Some("/work/three/app")),
            at("mac", Some("/work/other")),
        ]);
        assert_eq!(names(&groups), [Some("one/App"), Some("two/app"), Some("three/app"), Some("other")]);
    }

    #[test]
    fn waiting_projects_come_first_and_those_in_no_folder_last() {
        let mut conversations =
            vec![at("mac", None), at("mac", Some("/a")), at("mac", Some("/b")), at("mac", Some("/c")), at("pc", None)];
        conversations[0].waiting = true;
        conversations[3].waiting = true;
        let groups = group_projects(conversations);
        assert_eq!(names(&groups), [Some("c"), Some("a"), Some("b"), None]);
        assert_eq!(groups[3].members, [0, 4]);
        assert_eq!(groups[3].id, "ungrouped");
    }

    #[test]
    fn a_root_is_a_project_and_an_empty_path_is_not() {
        let groups = group_projects(vec![at("mac", Some("  ")), at("mac", Some("/")), at("pc", Some(r"C:\"))]);
        assert_eq!(names(&groups), [Some("/"), Some(r"C:\"), None]);
    }

    #[test]
    fn nothing_groups_to_nothing() {
        assert!(group_projects(Vec::new()).is_empty());
    }
}
