use super::{Library, Plugin, Result, bridge::Broker, canonical, err};
use crate::plugins::{declarative::CallContext, worker};
use dolina_plugin_api::jobs::{Job, Provider, accepts};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Binding {
    pub plugin: String,
    pub label: String,
    pub job: Job,
    pub project: PathBuf,
    dirs: Vec<PathBuf>,
    snapshot: PathBuf,
    digest: String,
    /// Absent on legacy process jobs and Workers. An unbound job must never
    /// silently acquire a native implementation, even at the same package digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_revision: Option<String>,
    pub input: Value,
    pub scope: String,
    #[serde(default)]
    pub approved: bool,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub diagnose: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Execution {
    pub binding: Binding,
    pub request: String,
    pub plan: u64,
    pub handle: Option<String>,
    pub cursor: u64,
    pub cancel: bool,
    pub report: Option<String>,
    pub started: u64,
    pub after: Option<crate::automation::Point>,
    #[serde(default)]
    pub diagnosis:Option<String>,
    #[serde(default)]
    pub counts:Vec<Counts>,
}

#[derive(Clone,Debug,Serialize,Deserialize)]
pub(crate) struct Counts{
    pub passed:u32,
    pub failed:u32,
    pub skipped:u32
}

#[derive(Debug, Deserialize)]
pub(crate) struct Receipt {
    pub state: String,
    pub handle: Option<String>,
    pub cursor: Option<u64>,
    pub summary: Option<String>,
    pub report: Option<String>,
    pub progress: Option<Value>,
    #[serde(default)]
    pub counts:Vec<Counts>,
}

#[derive(Clone,PartialEq,Eq,Hash)]
pub(crate) struct FeedKey {
    pub root:PathBuf,
    pub project:PathBuf,
    pub plugin:String,
    pub snapshot:PathBuf,
    pub service:String,
    pub task:String,
    pub run:String,
    pub version:u64,
}
#[derive(Default)]
struct Feed {
    updated:Option<std::time::Instant>,
    progress:Option<Value>,
    cursor:u64,
}
type Slot=std::sync::Arc<std::sync::Mutex<Feed>>;
fn feed(key:FeedKey)->Slot{
    use std::{collections::HashMap,sync::{LazyLock,Mutex}};
    static FEEDS:LazyLock<Mutex<HashMap<FeedKey,Slot>>>=LazyLock::new(Default::default);
    let mut slots=FEEDS.lock().unwrap_or_else(|e|e.into_inner());
    if slots.len()>=128 {
        slots.retain(|_,v|std::sync::Arc::strong_count(v)>1 || v.try_lock().is_ok_and(|f|f.updated.is_some_and(|t|t.elapsed().as_secs()<10)));
        if slots.len()>=128 && !slots.contains_key(&key) {return Slot::default()}
    }
    slots.entry(key).or_default().clone()
}

impl FeedKey{
    pub fn read(self,load:impl FnOnce(u64)->Result<Value>)->Result<Option<Value>>{
        let id=self.run.clone();
        let slot=feed(self);
        let mut state=slot.lock().map_err(err)?;
        if state.updated.is_some_and(|t|t.elapsed().as_millis()<1750){return Ok(state.progress.clone())}
        let value=load(state.cursor)?;
        if value["runId"].as_str()!=Some(&id) || value["progress"]["run"]["runId"].as_str()!=Some(&id){return Ok(None)}
        let cursor=value["nextSeq"].as_u64().unwrap_or_default();
        if cursor<state.cursor {return Err("运行状态游标回退".into())}
        state.cursor=cursor;
        state.progress=Some(value["progress"].clone());
        state.updated=Some(std::time::Instant::now());
        Ok(state.progress.clone())
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Origin(PathBuf,PathBuf,String,String);

pub(crate) fn changes(root:&Path,project:&Path,owner:&str,server:&str,notify:bool)->u64{
    use std::{collections::BTreeMap,sync::{Mutex,LazyLock}};
    static CHANGES:LazyLock<Mutex<BTreeMap<Origin,u64>>>=LazyLock::new(Default::default);
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    let mut map=CHANGES.lock().unwrap_or_else(|e|e.into_inner());
    let origin=Origin(root.into(),project.into(),owner.into(),server.into());
    if notify{
        if map.len()>=512 && !map.contains_key(&origin) {
            if let Some(first)=map.iter().min_by_key(|(_,v)|**v).map(|(k,_)|k.clone()){map.remove(&first);}
        }
        map.insert(origin.clone(),NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed));
    }
    map.get(&origin).copied().unwrap_or_default()
}

fn definitions(plugin: &Plugin) -> &[Job] {
    plugin.worker.as_ref().map_or(&plugin.declarations.jobs, |review| &review.manifest.contributes.jobs)
}

struct LocalService<'a> {
    service: &'a super::Mcp,
    execute: &'a str,
    revision: Option<String>,
}

// Resolve from the same library snapshot as the job. None means Worker only.
// The broker checks the live permissions again immediately before dispatch.
fn local_service<'a>(
    plugin: &Plugin,
    job: &'a Job,
    services: &'a [super::Mcp],
    project: &Path,
) -> Result<Option<LocalService<'a>>> {
    let Provider::Mcp { server, execute } = &job.provider else {
        return if plugin.worker.is_some() { Ok(None) } else { Err("任务提供方不匹配".into()) };
    };
    let service = services.iter().find(|s| s.name == *server && s.owner.as_ref() == Some(&plugin.id))
        .ok_or("找不到插件服务")?;
    if plugin.worker.is_some() || !matches!(service.transport, super::Transport::Stdio { .. })
        || !service.on || service.options.manual || !service.scope.includes(project) || !service.ask_writes
        || service.blocked.contains(execute)
        || service.allowed.as_ref().is_some_and(|allowed| !allowed.contains(execute))
        || plugin.declarations.tool(server, execute).is_none_or(|spec| {
            spec.ui_only || spec.category != Some(crate::plugins::declarative::ToolCategory::Execute)
        })
    {
        return Err("插件运行授权已变更".into());
    }
    // The package digest is already pinned separately in Binding. Do not
    // re-read the package just to compare the linked implementation revision.
    let revision = super::native_commands::linked_revision(service)?.map(str::to_owned);
    Ok(Some(LocalService { service, execute, revision }))
}

fn pause(reason: String) -> String {
    if reason.starts_with("计划已暂停") { reason } else { format!("计划已暂停，{reason}") }
}

fn directories(root:&Path, project:&Path) -> Result<Vec<PathBuf>> {
    let saved = crate::store::load_projects_at(&root.join("projects.json")).map_err(err)?;
    let owner=crate::store::owning_project(&saved,project).filter(|entry| canonical(&entry.cwd)==project);
    Ok(std::iter::once(project.to_path_buf()).chain(owner.into_iter().flat_map(|entry|entry.config.extra_dirs.iter().map(|dir|canonical(dir)))).collect())
}

pub(crate) fn choices(root:&Path,project:&Path) -> Result<Vec<Binding>> {
    scoped_choices(root, project, None)
}

pub(super) fn schedulable(plugin:&Plugin, services:&[super::Mcp])->bool {
    definitions(plugin).iter().any(|job|job.schedule) && definitions(plugin).iter().all(|job| match &job.provider{
        Provider::Worker=>true,
        Provider::Mcp{server,..}=>services.iter().any(|s|s.name==*server && s.owner.as_ref()==Some(&plugin.id))
    })
}

fn scoped_choices(root:&Path,project:&Path,providers:Option<&[String]>)->Result<Vec<Binding>>{
    let project=canonical(project);
    let dirs=directories(root,&project)?;
    let mut choices=vec![];
    let library = Library::load(root)?;
    for plugin in library.plugins.iter().filter(|item| providers.is_none_or(|ids|ids.contains(&item.id)) && item.active(&project,&Default::default())) {
        for job in definitions(plugin).iter().filter(|job|job.schedule) {
            let native_revision = match local_service(plugin, job, &library.mcp, &project) {
                Ok(service) => service.and_then(|local| local.revision),
                Err(error) => {
                    log::warn!("{} · {}: {error}", plugin.name, job.title);
                    continue;
                }
            };
            let mut binding=Binding {plugin:plugin.id.clone(),label:format!("{} · {}",plugin.name,job.title),job:job.clone(),project:project.clone(),
                dirs:dirs.clone(),snapshot:plugin.dir.clone(),digest:worker::fingerprint(&plugin.dir)?,native_revision,input:Value::Null,scope:String::new(),approved:false,background:false,diagnose:None};
            let description=match binding.call(root,"describe",json!({})) {
                Ok(value)=>value,
                Err(error)=>{log::warn!("{}: {error}",binding.label);continue;}
            };
            binding.scope=description["scope"].as_str().unwrap_or_default().chars().take(512).collect();
            for preset in description["presets"].as_array().into_iter().flatten().take(64) {
                let Some(title)=preset["title"].as_str().filter(|title|!title.is_empty() && title.len()<=256 && !title.chars().any(char::is_control)) else {continue};
                if accepts(&job.input,&preset["input"]) && preset["input"].to_string().len()<=8192 {
                    choices.push(Binding{label:format!("{} · {}",binding.label,title),input:preset["input"].clone(),..binding.clone()});
                }
            }
        }
    }
    Ok(choices)
}

pub(super) fn proposal(root:&Path,project:&Path,providers:&[String],name:&str,args:&Value)->Result<Value>{
    use sha2::{Digest, Sha256};
    use crate::automation::{Repeat,Plan};
    if !crate::plugins::is_active(root,worker::points::AUTOMATION){return Err("自动化已关闭".into())}
    let choices=scoped_choices(root,project,Some(providers))?;
    let key=|binding:&Binding|format!("{:x}",Sha256::digest(serde_json::to_vec(binding).unwrap()));
    if name=="list_scheduled_jobs" {
        return Ok(json!(choices.iter().map(|b|json!({"preset":key(b),"label":b.label,"input":b.input})).collect::<Vec<_>>()));
    }
    if name!="propose_schedule"{return Err("未知自动化工具".into())}
    let job=choices.into_iter().find(|b|Some(key(b).as_str())==args["preset"].as_str()).ok_or("预设不可用，请重新列出任务")?;
    let name=args["name"].as_str().map(str::trim).filter(|s|!s.is_empty() && s.chars().count()<=80 && !s.chars().any(char::is_control)).ok_or("任务名称无效")?;
    let time=chrono::NaiveTime::parse_from_str(args["time"].as_str().unwrap_or_default(),"%H:%M").map_err(err)?;
    let (repeat,weekday)=match args["repeat"].as_str(){
        Some("daily")=>(Repeat::Daily,0),Some("weekdays")=>(Repeat::Weekdays,0),
        Some("weekly")=>(Repeat::Weekly,args["weekday"].as_u64().filter(|n|(1..=7).contains(n)).ok_or("星期应为 1 到 7")? as u8-1),
        _=>return Err("日期规则无效".into())
    };
    let draft=Plan{model_route:None,id:0,project:project.into(),name:name.into(),agent:"plugin".into(),prompt:String::new(),job:Some(job),repeat,weekday,time,enabled:false,since:agent_core::now_ms(),trigger:None,after:None};
    let path=root.join("schedule-drafts");
    std::fs::create_dir_all(&path).map_err(err)?;
    let mut file=tempfile::NamedTempFile::new_in(&path).map_err(err)?;
    serde_json::to_writer(&mut file,&draft).map_err(err)?;
    file.as_file().sync_all().map_err(err)?;
    file.persist(path.join(format!("{}.json",agent_core::ConversationId::new_v4()))).map_err(err)?;
    Ok(json!({"enabled":false,"message":"草稿已生成，请在自动化中编辑、确认权限后再启用。"}))
}

impl Binding {
    pub fn same_preset(&self, other:&Self)->bool{
        let mut proposal=other.clone();
        proposal.approved=self.approved;
        proposal.diagnose=self.diagnose.clone();
        proposal.background=self.background;
        self==&proposal
    }

    fn check_revision(&self, current: Option<&str>) -> Result<()> {
        if self.native_revision.as_deref() != current || current.is_some_and(str::is_empty) {
            return Err("计划已暂停，任务执行程序已切换或更新，请重新确认计划".into());
        }
        Ok(())
    }

    fn call(&self,root:&Path,operation:&str,mut params:Value)->Result<Value>{
        if operation == "start" {
            let saved = crate::store::load_projects_at(&root.join("projects.json")).map_err(err)?;
            if !saved.iter().any(|entry| canonical(&entry.cwd) == self.project) {
                return Err("计划已暂停，项目已移除或目录已变化".into());
            }
        }
        if !self.project.is_dir() || self.dirs!=directories(root,&self.project)? || self.dirs.iter().any(|dir|!dir.is_dir()) {
            return Err("计划已暂停，项目目录已变化，请重新确认计划".into());
        }
        let library=Library::load(root)?;
        let plugin=library.plugins.iter().find(|item|item.id==self.plugin && item.dir==self.snapshot && item.active(&self.project,&Default::default()) && definitions(item).contains(&self.job))
            .ok_or("计划已暂停，插件已停用或任务版本已变化，请重新确认计划")?;
        // A new preset can be discovered in a headless process, and its fresh
        // fingerprint alone cannot establish the install-time signature. Also
        // check before dispatch to an already pooled provider. Polls still use
        // the exact package pin below without repeating signature verification.
        if matches!(operation, "describe" | "start") {
            crate::plugins::desktop::verify_snapshot(plugin).map_err(pause)?;
        }
        if !self.job.schedule || worker::fingerprint(&plugin.dir).map_err(pause)?!=self.digest {
            return Err("计划已暂停，插件内容已变更，请重新审核".into());
        }
        let local = local_service(plugin, &self.job, &library.mcp, &self.project).map_err(pause)?;
        self.check_revision(local.as_ref().and_then(|provider| provider.revision.as_deref()))?;
        let method=format!("jobs.{operation}");
        params["job"]=json!(self.job.id);
        let Some(LocalService { service, execute, .. }) = local else {
            return worker::job_call(root, &self.project, plugin, &method, params);
        };
        if plugin.declarations.wants(CallContext::Project) {
            params["project"]=json!({"root":self.project,"dirs":self.dirs,"name":crate::store::project_name(&self.project)});
        }
        if plugin.declarations.wants(CallContext::HostProcess) {params["host"]=json!(std::process::id());}
        let id=agent_core::ConversationId::new_v4().to_string();
        Broker::new(root,&self.project,Path::new(&id),&id,vec![service.clone()],false)
            .job_request(&service.name,plugin,execute,&method,params)
    }
}

#[cfg(test)]
#[path = "jobs/binding_tests.rs"]
mod binding_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{catalog,PluginScope};

    #[test]
    #[ignore = "requires Node and isolated plugin fixtures"]
    fn installed_job_providers_recover_and_respect_scope() {
        let root=std::env::var_os("DOLINA_DATA_DIR").map(PathBuf::from).unwrap().canonicalize().unwrap();
        assert!(root.starts_with("/private/tmp") && root.join("isolated-test").is_file());
        assert!(Library::load(&root).unwrap().plugins.is_empty());
        let project=root.join("suite");
        std::fs::create_dir(&project).unwrap();
        let fixture=PathBuf::from(std::env::var_os("TESTLAB_QA_PACKAGE").unwrap()).canonicalize().unwrap();
        #[cfg(unix)]
        {
            // The suite owns its Playwright dependencies. A packed plugin need
            // not be installed below the development workspace.
            let modules = std::env::var_os("TESTLAB_QA_NODE_MODULES")
                .map(PathBuf::from).unwrap_or_else(|| fixture.join("../../node_modules"))
                .canonicalize().expect("set TESTLAB_QA_NODE_MODULES to the offline suite dependencies");
            assert!(modules.join("@playwright/test/package.json").is_file());
            std::os::unix::fs::symlink(modules,project.join("node_modules")).unwrap();
        }
        std::fs::write(project.join("playwright.config.ts"),"export default { projects: [{name:'api'}] }").unwrap();
        std::fs::write(project.join("scheduled.spec.ts"),"import {test,expect} from '@playwright/test'; test('scheduled',async()=>expect(1+1).toBe(2));").unwrap();
        std::fs::write(root.join("projects.json"),serde_json::to_vec(&json!([[project,{}]])).unwrap()).unwrap();
        let example=Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/scheduled-check").canonicalize().unwrap();
        for folder in [example,fixture] {
            let mut draft=catalog::plugin_source(folder.to_str().unwrap()).unwrap();
            draft.plugin.scope=PluginScope::Project{root:project.clone()};
            if draft.plugin.worker.is_some(){
                catalog::prepare_worker_review(&root,&mut draft).unwrap();
                catalog::install_reviewed_worker(&root,draft,catalog::WorkerConsent{checked:[dolina_plugin_api::Capability::Storage].into(),..Default::default()}).unwrap();
            } else {catalog::install_plugin(&root,draft).unwrap();}
        }
        assert!(choices(&root,&root).unwrap().is_empty());
        let choices=choices(&root,&project).unwrap();
        assert_eq!(choices.len(),3,"{choices:?}");
        let providers=choices.iter().map(|b|b.plugin.clone()).collect::<Vec<_>>();
        let list=proposal(&root,&project,&providers,"list_scheduled_jobs",&json!({})).unwrap();
        let args=json!({"name":"工作日回归","time":"22:00","repeat":"weekdays","preset":list[0]["preset"]});
        assert!(proposal(&root,&project,&[],"propose_schedule",&args).is_err());
        assert_eq!(proposal(&root,&project,&providers,"propose_schedule",&args).unwrap()["enabled"],false);
        let mut journal=crate::automation::Journal::default();
        assert_eq!(journal.import_drafts(&root).len(),1);
        assert!(crate::automation::Run::plugin(&journal.plans[0],123,true).is_none());
        for (index,mut binding) in choices.into_iter().enumerate(){
            binding.approved=true;
            let worker=matches!(binding.job.provider,Provider::Worker);
            let mut plan=journal.plans[0].clone();
            plan.id=2+index as u64;
            plan.job=Some(binding);
            plan.enabled=true;
            journal.plans.push(plan.clone());
            let mut job=journal.register_plugin(&plan,123,true).unwrap();
            journal.save(&root).unwrap();
            // Simulate exit after registration but before receiving a handle.
            let project_file = root.join("projects.json");
            let contents = std::fs::read(&project_file).unwrap();
            std::fs::write(&project_file, "[]").unwrap();
            assert!(job.step(&root,true).unwrap_err().contains("项目已移除"));
            std::fs::write(project_file,contents).unwrap();
            let first=job.step(&root,false).unwrap();
            assert!(first.handle.is_some());
            let recovered=job.step(&root,false).unwrap();
            assert_eq!(recovered.handle,first.handle);
            job.handle=first.handle;
            job.cancel=worker;
            for attempt in 0..100{
                let reply=job.step(&root,false).unwrap();
                if matches!(reply.state.as_str(),"cancelled"|"passed"){
                    assert_eq!(reply.state,if worker {"cancelled"}else{"passed"});
                    if !worker {assert_eq!(reply.report,job.handle);}
                    break;
                }
                assert!(attempt<99,"{reply:?}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            job.binding.digest.clear();
            assert!(job.step(&root,false).is_err());
        }
    }
}

impl Execution {
    pub fn new(binding:Binding, plan:u64,at:u64,manual:bool,after:Option<crate::automation::Point>)->Self{
        let request=if manual {format!("m{}",agent_core::ConversationId::new_v4())}else{format!("p{plan}_{at}")};
        Self{binding,plan,request,handle:None,cursor:0,cancel:false,report:None,started:agent_core::now_ms(),after,diagnosis:None,counts:vec![]}
    }

    // Re-read the saved intent after describe, which may have waited on another
    // process. An edit, pause or cancellation during that wait must win.
    fn authorize_start(&self, root: &Path) -> Result<String> {
        use crate::automation::{Journal, RunStatus};
        let saved = Journal::load(root).map_err(err)?;
        let run = saved.runs.iter().find(|run| {
            run.status == RunStatus::Running && run.task == self.plan &&
                run.job.as_ref().is_some_and(|j| j.request == self.request && j.plan == self.plan &&
                    j.binding == self.binding && j.handle.is_none() && !j.cancel)
        }).ok_or("计划已暂停，未找到有效的运行请求")?;
        let plan = saved.plans.iter().find(|p| p.id == self.plan && p.project == self.binding.project)
            .ok_or("计划已暂停，项目或任务已变化")?;
        if !run.manual && (!plan.enabled || plan.job.as_ref() != Some(&self.binding)) {
            return Err("计划已暂停，任务已停用或授权已变化".into());
        }
        if !crate::plugins::is_active(root, crate::plugins::worker::points::AUTOMATION) {
            return Err("计划已暂停，自动化已停用".into());
        }
        Ok(plan.name.clone())
    }

    pub fn step(&self,root:&Path,first:bool)->Result<Receipt>{
        let binding=&self.binding;
        if !binding.approved {return Err("计划已暂停，执行未授权".into())}
        if binding.job.version == 0 || !accepts(&binding.job.input, &binding.input)
            || binding.input.to_string().len() > 8192
        {
            return Err("计划已暂停，任务版本或输入已失效".into());
        }
        let mut params=json!({"requestId":self.request,"plan":self.plan,"cursor":self.cursor,"handle":self.handle});
        let operation=match &self.handle {
            None if first && !self.cancel => {
                let description=binding.call(root,"describe",json!({})).map_err(pause)?;
                if description["scope"].as_str().unwrap_or_default()!=binding.scope || !description["presets"].as_array().is_some_and(|list|list.iter().any(|preset|preset["input"]==binding.input)){
                    return Err("计划已暂停，执行范围或配置已变化，请重新确认".into())
                }
                let title = self.authorize_start(root)?;
                if matches!(binding.job.provider, Provider::Mcp { .. }) {
                    params["planTitle"] = json!(title);
                }
                params["input"]=binding.input.clone();
                params["scope"]=json!(binding.scope);
                "start"
            }
            None=>"lookup",
            Some(_) if self.cancel=>"cancel",
            Some(_)=>"status"
        };
        let receipt:Receipt=serde_json::from_value(binding.call(root,operation,params.clone())?).map_err(err)?;
        if receipt.state == "missing" && operation == "lookup" {
            if receipt.handle.is_some() { return Err("未受理回执不能包含运行标识".into()); }
            if self.cancel {
                return Ok(Receipt { state: "cancelled".into(), ..receipt });
            }
            // Recover the short gap between durable reservation and dispatch.
            // A timeout alone never authorizes another start, nor does manual consent.
            if !first && self.request.starts_with('p') &&
                agent_core::now_ms().saturating_sub(self.started) <= crate::automation::LATE_MS {
                return self.step(root, true);
            }
            return Ok(receipt);
        }
        let handle=receipt.handle.as_deref().filter(|id|!id.is_empty() && id.len()<=160 && !id.chars().any(char::is_control)).ok_or("运行回执缺少标识")?;
        if self.handle.as_ref().is_some_and(|id|id!=handle) || receipt.cursor.is_some_and(|cursor|cursor<self.cursor) {
            return Err("运行回执或进度不匹配".into());
        }
        if let Provider::Mcp{server,execute}=&binding.job.provider
            && let Some(progress)=&receipt.progress
            && progress["run"]["runId"]==handle && progress["run"]["state"]==receipt.state {
            let key=FeedKey{root:root.into(),project:binding.project.clone(),plugin:binding.plugin.clone(),snapshot:binding.snapshot.clone(),service:server.clone(),task:execute.clone(),run:handle.into(),version:super::library_change()};
            let slot=feed(key);
            let mut state=slot.lock().map_err(err)?;
            if let Some(cursor)=receipt.cursor && cursor>=state.cursor {
                state.progress=Some(progress.clone());
                state.cursor=cursor;
                state.updated=Some(std::time::Instant::now());
            }
        }
        match receipt.state.as_str() {
            "passed"|"failed"|"cancelled"|"interrupted"|"error"=>{
                params["handle"]=json!(handle);
                let result:Receipt=serde_json::from_value(binding.call(root,"result",params)?).map_err(err)?;
                if result.handle!=receipt.handle || result.state!=receipt.state {return Err("结果与运行不匹配".into());}
                Ok(result)
            }
            "queued"|"building"|"running"|"cancelling"=>Ok(receipt),
            _=>Err("未知任务状态".into())
        }
    }
}
