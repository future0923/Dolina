//! M4 surface protocol. Workers supply semantic data;
//! hosts own the presentation, navigation, focus, and action dispatch.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub const API: &str = "1.4";
pub const MAX_VIEWS: usize = 8;
pub const MAX_STATUS_ITEMS: usize = 4;
pub const MAX_TREE_BYTES: usize = 256 * 1024;
pub const MAX_NODES: usize = 2000;
const MAX_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub id: String,
    pub title: String,
    pub surface: Surface,
    #[serde(default, rename = "taskSource", skip_serializing_if = "Option::is_none")]
    pub task_source: Option<String>,
    #[serde(default, rename = "taskMcp", skip_serializing_if = "Option::is_none")]
    pub task_mcp: Option<crate::composer::TaskMcp>,
    #[serde(default, rename = "taskConnection", skip_serializing_if = "Option::is_none")]
    pub task_connection: Option<TaskConnection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<crate::task_spec::Spec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskConnection {
    SharedPassword,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Surface {
    SidebarPage,
    TaskSource,
    ComposerButton,
    ComposerSource,
}

impl Surface {
    pub fn composer(self) -> bool {
        matches!(self, Self::ComposerButton | Self::ComposerSource)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusItem {
    pub id: String,
    pub title: String,
    pub view: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusValue {
    pub text: String,
    pub tone: Tone,
    pub detail: Option<String>,
}

pub fn validate_status_items(items: &[StatusItem], views: &[View]) -> Result<(), String> {
    if items.len() > MAX_STATUS_ITEMS { return Err("底栏状态项超过 4 个".into()); }
    let mut ids = BTreeSet::new();
    for item in items {
        if !valid_id(&item.id) || !ids.insert(&item.id) || !views.iter().any(|view| view.id == item.view) {
            return Err("状态项 ID 无效或重复，或者关联页面未声明".into());
        }
        text(Some(&Value::String(item.title.clone())), "状态项标题", 32, false)?;
    }
    Ok(())
}

impl StatusValue {
    pub fn decode(value: Value) -> Result<Option<Self>, String> {
        if value.is_null() { return Ok(None); }
        if serde_json::to_vec(&value).map_err(|error| error.to_string())?.len() > 4096 {
            return Err("状态项负载超过 4 KiB".into());
        }
        let snapshot: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        text(Some(&Value::String(snapshot.text.clone())), "状态正文", 32, false)?;
        if let Some(detail) = &snapshot.detail {
            text(Some(&Value::String(detail.clone())), "状态详情", 120, false)?;
        }
        Ok(Some(snapshot))
    }
}

#[cfg(test)]
#[test]
fn status_is_typed_bounded_and_has_no_action() {
    use serde_json::json;
    assert_eq!(StatusValue::decode(Value::Null).unwrap(), None);
    assert!(StatusValue::decode(json!({"text":"通过","tone":"success"})).unwrap().is_some());
    for value in [
        json!({"text":"通过","tone":"unknown"}),
        json!({"text":"通过","tone":"success","url":"https://example.invalid"}),
        json!({"text":"通过","tone":"success","action":"build"}),
        json!({"text":"通过","tone":"success","detail":"a".repeat(121)}),
        json!({"text":"亮".repeat(33),"tone":"success"}),
    ] { assert!(StatusValue::decode(value).is_err()); }
    let view = View { id: "build".into(), title: "构建状态".into(), surface: Surface::SidebarPage, task_source: None, task_mcp: None, task_connection: None, task: None };
    let item = StatusItem { id: "summary".into(), title: "构建".into(), view: "build".into() };
    assert!(validate_status_items(std::slice::from_ref(&item), &[]).is_err());
    assert!(validate_status_items(&[item.clone(), item.clone()], std::slice::from_ref(&view)).is_err());
    assert!(validate_status_items(&[item], &[view]).is_ok());
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Node {
    Split { left: Box<Node>, right: Box<Node>, basis: u16, below: u16 },
    Outline { children: Vec<Node> },
    Branch { title: String, action: String, expanded: bool, children: Vec<Node> },
    Meter { label: String, value: String, #[serde(skip_serializing_if = "Option::is_none")] detail: Option<String> },
    Panel { children: Vec<Node> },
    Columns { basis: u16, children: Vec<Node> },
    Tabs { selected: String, items: Vec<Node> },
    Table { headers: Vec<String>, rows: Vec<Vec<Node>> },
    Stack {
        children: Vec<Node>,
    },
    Row {
        children: Vec<Node>,
    },
    Heading {
        text: String,
    },
    Text {
        text: String,
    },
    Quote {
        text: String,
    },
    Badge {
        text: String,
        tone: Tone,
    },
    Button {
        text: String,
        action: String,
        disabled: bool,
    },
    List {
        items: Vec<Node>,
    },
    ListItem {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
    },
    KeyValue {
        label: String,
        value: String,
    },
    EmptyState {
        title: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Callout {
        text: String,
        tone: Tone,
    },
    Progress {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<u32>,
        max: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Unknown nodes remain inert; their attributes and children are discarded.
    Unsupported {
        component: String,
    },
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-')
}

pub fn validate_views(views: &[View]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    if views.len() > MAX_VIEWS {
        return Err("插件页超过 8 个".into());
    }
    for view in views {
        if !valid_id(&view.id) || !seen.insert(&view.id) {
            return Err("插件页 ID 无效或重复".into());
        }
        text(
            Some(&Value::String(view.title.clone())),
            "页面标题",
            64,
            false,
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag="kind",rename_all="camelCase",deny_unknown_fields)]
enum Update {
    Snapshot { revision:u64, root:Value },
    Patch { base:u64, next:u64, ops:Vec<Change> },
}

#[derive(Deserialize)]
#[serde(tag="op",rename_all="camelCase",deny_unknown_fields)]
enum Change { Replace {key:String,node:Value} }

fn replace_key(root:&mut Value,key:&str,node:&Value)->bool{
    if root.get("key").and_then(Value::as_str)==Some(key) {
        *root=node.clone();
        return true;
    }
    match root {
        Value::Object(map)=>map.values_mut().any(|v|replace_key(v,key,node)),
        Value::Array(items)=>items.iter_mut().any(|v|replace_key(v,key,node)),
        _=>false
    }
}

fn strip_keys(value:&mut Value,seen:&mut BTreeSet<String>)->Result<(),String>{
    match value{
        Value::Object(map)=>{
            if let Some(key)=map.remove("key"){
                let key=text(Some(&key),"key",128,false)?;
                if !seen.insert(key){return Err("页面节点 key 重复".into())}
            }
            for v in map.values_mut(){strip_keys(v,seen)?;}
        }
        Value::Array(items)=>for v in items{strip_keys(v,seen)?;},
        _=>{}
    }
    Ok(())
}

/// Type-checked render result and the exact set of enabled actions it exposed.
#[derive(Debug, Serialize)]
pub struct Tree {
    pub root: Node,
    pub actions: BTreeSet<String>,
    pub unsupported: usize,
    #[serde(skip)]
    pub revision: u64,
    #[serde(skip)]
    document: Option<Value>,
}

impl Tree {
    pub fn decode(value: &Value) -> Result<Self, String> {
        if serde_json::to_vec(value).map_err(|e| e.to_string())?.len() > MAX_TREE_BYTES {
            return Err("组件树超过 256 KiB".into());
        }
        let mut budget = Budget::default();
        let root = read(value, 1, &mut budget)?;
        Ok(Self {
            root,
            actions: budget.enabled,
            unsupported: budget.unsupported,
            revision: 0,
            document: None,
        })
    }

    pub fn response(previous: Option<&Self>, value:&Value) -> Result<Self,String>{
        if value.get("type").is_some(){
            if previous.is_some_and(|tree|tree.revision!=0){return Err("页面协议发生变化".into())}
            return Self::decode(value)
        }
        let update: Update=serde_json::from_value(value.clone()).map_err(|e|e.to_string())?;
        let (revision,document)=match update{
            Update::Snapshot{revision,root}=>{
                if revision<=previous.map_or(0,|tree|tree.revision){return Err("页面版本已过期".into())}
                (revision,root)
            }
            Update::Patch{base,next,ops}=>{
                let old=previous.filter(|t|t.revision==base && next>base).ok_or("页面版本不匹配")?;
                let mut root=old.document.clone().ok_or("缺少初始页面")?;
                if ops.is_empty() || ops.len()>64{return Err("页面更新数量无效".into())}
                let mut changed=BTreeSet::new();
                for op in ops {
                    let Change::Replace{key,node}=op;
                    if node.get("key").and_then(Value::as_str)!=Some(&key) || !changed.insert(key.clone()) || !replace_key(&mut root,&key,&node){
                        return Err("页面更新目标无效".into())
                    }
                }
                (next,root)
            }
        };
        let mut clean=document.clone();
        strip_keys(&mut clean,&mut BTreeSet::new())?;
        let mut tree=Self::decode(&clean)?;
        tree.revision=revision;
        tree.document=Some(document);
        Ok(tree)
    }

    pub fn authorize_action(&self, action: &str) -> Result<(), String> {
        if self.actions.contains(action) {
            Ok(())
        } else {
            Err("动作未在当前组件树中启用".into())
        }
    }
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    unsupported: usize,
    all_actions: BTreeSet<String>,
    ids: BTreeSet<String>,
    enabled: BTreeSet<String>,
}

fn text(
    value: Option<&Value>,
    field: &str,
    limit: usize,
    multiline: bool,
) -> Result<String, String> {
    let value = value
        .and_then(Value::as_str)
        .ok_or_else(|| format!("组件字段 {field} 必须为文本"))?;
    if value.trim().is_empty()
        || value.chars().count() > limit
        || value
            .chars()
            .any(|ch| ch.is_control() && !(multiline && ch == '\n'))
    {
        return Err(format!("组件字段 {field} 为空、过长或含控制字符"));
    }
    Ok(value.to_owned())
}

fn fields(object: &Map<String, Value>, names: &[&str]) -> Result<(), String> {
    if object
        .keys()
        .any(|key| key != "type" && !names.contains(&key.as_str()))
    {
        return Err("组件含有不支持的属性".into());
    }
    Ok(())
}

fn children(
    object: &Map<String, Value>,
    key: &str,
    depth: usize,
    budget: &mut Budget,
) -> Result<Vec<Node>, String> {
    let values = object
        .get(key)
        .and_then(Value::as_array)
        .ok_or("容器组件必须提供子项列表")?;
    if values.len() > MAX_NODES {
        return Err("组件树超过节点限制".into());
    }
    values
        .iter()
        .map(|value| read(value, depth + 1, budget))
        .collect()
}

fn read(value: &Value, depth: usize, budget: &mut Budget) -> Result<Node, String> {
    budget.nodes += 1;
    if budget.nodes > MAX_NODES || depth > MAX_DEPTH {
        return Err("组件树超过层数或节点限制".into());
    }
    let o = value.as_object().ok_or("组件节点必须为对象")?;
    let kind = text(o.get("type"), "type", 64, false)?;
    if !valid_id(&kind) {
        return Err("组件类型格式无效".into());
    }
    let t = |key, max| text(o.get(key), key, max, false);
    let optional = |key, max| {
        o.get(key)
            .map(|v| text(Some(v), key, max, false))
            .transpose()
    };
    let tone = || {
        o.get("tone").map_or(Ok(Tone::Neutral), |v| {
            serde_json::from_value(v.clone()).map_err(|_| "组件色调无效".to_owned())
        })
    };
    Ok(match kind.as_str() {
        "split" => {
            fields(o,&["left","right","basis","below"])?;
            let dim=|key:&str,default:u64|o.get(key).map_or(Ok(default),|v|v.as_u64().filter(|n|(160..=1600).contains(n)).ok_or("分栏尺寸无效"));
            let basis=dim("basis",320)?;
            let below=dim("below",720)?;
            if below<basis+120 {return Err("分栏断点过小".into())}
            Node::Split{basis:basis as u16,below:below as u16,left:Box::new(read(&value["left"],depth+1,budget)?),right:Box::new(read(&value["right"],depth+1,budget)?)}
        }
        "outline" => {
            fields(o,&["children"])?;
            Node::Outline{children:children(o,"children",depth,budget)?}
        }
        "branch" => {
            fields(o,&["title","action","expanded","children"])?;
            let action=t("action",64)?;
            if !valid_id(&action)||!budget.all_actions.insert(action.clone()){return Err("树节点动作无效或重复".into())}
            budget.enabled.insert(action.clone());
            let expanded=o.get("expanded").and_then(Value::as_bool).ok_or("树节点需要展开状态")?;
            let children=children(o,"children",depth,budget)?;
            if !expanded && !children.is_empty(){return Err("收起的分支不能提供隐藏操作".into())}
            Node::Branch{title:t("title",128)?,action,expanded,children}
        }
        "meter" => {
            fields(o,&["label","value","detail"])?;
            Node::Meter{label:t("label",80)?,value:t("value",80)?,detail:optional("detail",160)?}
        }
        "panel" => {
            fields(o,&["children"])?;
            Node::Panel{children:children(o,"children",depth,budget)?}
        }
        "columns" => {
            fields(o,&["children","basis"])?;
            let basis=match o.get("basis"){
                None=>280,
                Some(v)=>v.as_u64().filter(|n|(120..=960).contains(n)).ok_or("列宽应为 120 到 960")? as u16
            };
            Node::Columns{basis,children:children(o,"children",depth,budget)?}
        }
        "tabs" => {
            fields(o,&["selected","items"])?;
            let selected=t("selected",64)?;
            let items=children(o,"items",depth,budget)?;
            if !(2..=12).contains(&items.len()) || !items.iter().all(|n|matches!(n,Node::Button{..})) ||
                !items.iter().any(|n|matches!(n,Node::Button{action,disabled:false,..} if action==&selected)) {
                return Err("选项卡需要 2 到 12 个按钮及有效的当前选项".into())
            }
            budget.enabled.remove(&selected);
            Node::Tabs{selected,items}
        }
        "table" => {
            fields(o,&["headers","rows"])?;
            let headers=o.get("headers").and_then(Value::as_array).filter(|h|(1..=12).contains(&h.len())).ok_or("表格需要 1 到 12 个列名")?
                .iter().map(|h|text(Some(h),"headers",64,false)).collect::<Result<Vec<_>,_>>()?;
            let rows=o.get("rows").and_then(Value::as_array).filter(|r|r.len()<=200).ok_or("表格最多 200 行")?
                .iter().map(|line|{
                    line.as_array().filter(|row|row.len()==headers.len()).ok_or("表格行列不匹配")?
                        .iter().map(|v|read(v,depth+1,budget)).collect::<Result<Vec<_>,_>>()
                }).collect::<Result<Vec<_>,String>>()?;
            Node::Table{headers,rows}
        }
        "stack" => {
            fields(o, &["children"])?;
            Node::Stack {
                children: children(o, "children", depth, budget)?,
            }
        }
        "row" => {
            fields(o, &["children"])?;
            Node::Row {
                children: children(o, "children", depth, budget)?,
            }
        }
        "list" => {
            fields(o, &["items"])?;
            Node::List {
                items: children(o, "items", depth, budget)?,
            }
        }
        "heading" => {
            fields(o, &["text"])?;
            Node::Heading {
                text: t("text", 120)?,
            }
        }
        "text" => {
            fields(o, &["text"])?;
            Node::Text {
                text: text(o.get("text"), "text", 4096, true)?,
            }
        }
        "quote" => {
            fields(o, &["text"])?;
            Node::Quote { text: text(o.get("text"), "text", 4096, true)? }
        }
        "badge" => {
            fields(o, &["text", "tone"])?;
            Node::Badge {
                text: t("text", 64)?,
                tone: tone()?,
            }
        }
        "callout" => {
            fields(o, &["text", "tone"])?;
            Node::Callout {
                text: text(o.get("text"), "text", 1200, true)?,
                tone: tone()?,
            }
        }
        "keyValue" => {
            fields(o, &["label", "value"])?;
            Node::KeyValue {
                label: t("label", 64)?,
                value: t("value", 256)?,
            }
        }
        "listItem" => {
            fields(o, &["title", "detail", "badge"])?;
            Node::ListItem {
                title: t("title", 120)?,
                detail: optional("detail", 240)?,
                badge: optional("badge", 48)?,
            }
        }
        "emptyState" => {
            fields(o, &["title", "detail"])?;
            Node::EmptyState {
                title: t("title", 120)?,
                detail: optional("detail", 240)?,
            }
        }
        "progress" => {
            fields(o, &["id", "value", "max", "label"])?;
            let id = t("id", 64)?;
            if !valid_id(&id) || !budget.ids.insert(id.clone()) {
                return Err("进度条 ID 无效或重复".into());
            }
            let number = |key: &str| o.get(key).map(|n| {
                n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("进度必须为非负整数")
            }).transpose();
            let max = number("max")?.unwrap_or(100);
            let value = number("value")?;
            if max == 0 || value.is_some_and(|n| n > max) {
                return Err("进度超出范围".into());
            }
            Node::Progress { id, value, max, label: optional("label", 120)? }
        }
        "button" => {
            fields(o, &["text", "action", "disabled"])?;
            let action = t("action", 64)?;
            if !valid_id(&action) || !budget.all_actions.insert(action.clone()) {
                return Err("组件动作 ID 无效或重复".into());
            }
            let disabled = o
                .get("disabled")
                .map(|v| v.as_bool().ok_or("按钮 disabled 必须为布尔值"))
                .transpose()?
                .unwrap_or(false);
            if !disabled {
                budget.enabled.insert(action.clone());
            }
            Node::Button {
                text: t("text", 64)?,
                action,
                disabled,
            }
        }
        _ => {
            budget.unsupported += 1;
            Node::Unsupported { component: kind }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patches_validate_before_replacing_visible_actions(){
        let snapshot=json!({"kind":"snapshot","revision":1,"root":{"type":"outline","children":[{"key":"x","type":"button","action":"before","text":"打开"}]}});
        let tree=Tree::response(None,&snapshot).unwrap();
        let mut patch=json!({"kind":"patch","base":1,"next":2,"ops":[{"op":"replace","key":"x","node":{"key":"x","type":"button","action":"after","text":"关闭"}}]});
        let updated=Tree::response(Some(&tree),&patch).unwrap();
        assert!(updated.authorize_action("before").is_err());
        assert!(updated.authorize_action("after").is_ok());
        assert!(Tree::response(Some(&updated),&patch).is_err());
        patch["ops"][0]["node"]["type"]=json!("branch");
        assert!(Tree::response(Some(&tree),&patch).is_err());
        assert!(tree.authorize_action("before").is_ok());
        assert!(Tree::decode(&json!({"type":"branch","title":"收起","action":"show","expanded":false,"children":[{"type":"button","action":"hidden","text":"隐藏"}]})).is_err());
    }

    #[test]
    fn composed_page_actions_only_belong_to_rendered_controls(){
        let tree=Tree::decode(&json!({"type":"columns","children":[{"type":"panel","children":[
            {"type":"tabs","selected":"a","items":[{"type":"button","text":"A","action":"a"},{"type":"button","text":"B","action":"b"}]},
            {"type":"table","headers":["项目"],"rows":[[{"type":"button","text":"详情","action":"open"}]]}
        ]}]})).unwrap();
        assert_eq!(tree.actions,BTreeSet::from(["b".into(),"open".into()]));
        for bad in [json!({"type":"table","headers":["a"],"rows":[[]]}),json!({"type":"columns","basis":5,"children":[]}),json!({"type":"tabs","selected":"a","items":[]})]{
            assert!(Tree::decode(&bad).is_err());
        }
    }

    #[test]
    fn unknown_and_disabled_components_cannot_dispatch_actions() {
        let tree = Tree::decode(&json!({"type":"stack","children":[
            {"type":"future","children":[{"type":"button","text":"X","action":"hidden"}]},
            {"type":"button","text":"No","action":"blocked","disabled":true},
            {"type":"button","text":"Run","action":"refresh"}
        ]}))
        .unwrap();
        assert_eq!(tree.unsupported, 1);
        assert!(tree.authorize_action("hidden").is_err());
        assert!(tree.authorize_action("blocked").is_err());
        assert!(tree.authorize_action("refresh").is_ok());
    }

    #[test]
    fn denies_renderer_escape_and_tree_overflow() {
        assert!(Tree::decode(&json!({"type":"button","text":"Bad","action":"go","href":"https://example.invalid"})).is_err());
        let duplicate = json!({"type":"button","text":"Run","action":"go"});
        assert!(
            Tree::decode(&json!({"type":"row","children":[duplicate.clone(),duplicate]})).is_err()
        );
        let mut deep = json!({"type":"text","text":"leaf"});
        for _ in 0..MAX_DEPTH {
            deep = json!({"type":"row","children":[deep]});
        }
        assert!(Tree::decode(&deep).is_err());
        assert!(
            Tree::decode(
                &json!({"type":"row","children":vec![json!({"type":"text","text":"x"});MAX_NODES]})
            )
            .is_err()
        );
        assert!(Tree::decode(&json!({"type":"text","text":"x".repeat(MAX_TREE_BYTES)})).is_err());
    }
}
