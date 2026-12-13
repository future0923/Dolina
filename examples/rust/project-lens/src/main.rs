use peregrine_plugin_api::{
    service::{self, Request},
    ui::{Node, Node::*, Tone},
};

fn page(request: &Request) -> Result<Node, String> {
    if request.view != "overview" {
        return Err("未知入口".into());
    }
    let project = request.project.as_ref().ok_or("请先打开项目")?;
    let action = request.action.as_deref().unwrap_or("open");
    let expanded = match action {
        "open" | "refresh" => true,
        "close" => false,
        _ => return Err("未知动作".into()),
    };
    let mut git = 0;
    let rows = project
        .dirs
        .iter()
        .take(200)
        .map(|path| {
            let marker = path.join(".git").exists();
            git += usize::from(marker);
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            vec![
                Text {
                    text: if name.is_empty() { "/".into() } else { name },
                },
                Badge {
                    text: if marker { "Git" } else { "普通目录" }.into(),
                    tone: if marker { Tone::Success } else { Tone::Neutral },
                },
            ]
        })
        .collect::<Vec<_>>();
    let tree = Outline {
        children: vec![Branch {
            title: project.name.clone(),
            expanded,
            action: if expanded { "close" } else { "open" }.into(),
            children: if expanded {
                vec![Table {
                    headers: vec!["项目目录".into(), "类型".into()],
                    rows,
                }]
            } else {
                vec![]
            },
        }],
    };
    let stats = Panel {
        children: vec![
            Meter {
                label: "含 Git 标记的目录".into(),
                value: format!("{} / {}", git, project.dirs.len().min(200)),
                detail: Some("仅检查当前项目授权的前 200 个目录".into()),
            },
            Button {
                text: "重新检查".into(),
                action: "refresh".into(),
                disabled: false,
            },
        ],
    };
    Ok(Split {
        basis: 360,
        below: 680,
        left: Box::new(tree),
        right: Box::new(stats),
    })
}
fn main() -> std::io::Result<()> {
    service::serve(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), page)
}
