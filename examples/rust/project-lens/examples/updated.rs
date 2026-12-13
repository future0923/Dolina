// Second package used only by check-update.sh. Deliberately retain "refresh"
// so a stale event can have both the same action and the same wire revision.
use peregrine_plugin_api::{
    service::{self, Request},
    ui::{Node, Node::*},
};

fn page(request: &Request) -> Result<Node, String> {
    if request.view != "overview" {
        return Err("未知入口".into());
    }
    let project = request.project.as_ref().ok_or("请先打开项目")?;
    let filter = match request.action.as_deref() {
        None | Some("refresh") => false,
        Some("only-git") => true,
        _ => return Err("未知动作".into()),
    };
    let rows = project
        .dirs
        .iter()
        .take(200)
        .filter(|path| !filter || path.join(".git").exists())
        .map(|path| {
            vec![Text {
                text: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            }]
        })
        .collect();
    Ok(Panel {
        children: vec![
            Table {
                headers: vec!["授权目录".into()],
                rows,
            },
            Button {
                text: "仅看 Git".into(),
                action: "only-git".into(),
                disabled: filter,
            },
            Button {
                text: "重新检查".into(),
                action: "refresh".into(),
                disabled: false,
            },
        ],
    })
}

fn main() -> std::io::Result<()> {
    service::serve(env!("CARGO_PKG_NAME"), "0.2.0", page)
}
