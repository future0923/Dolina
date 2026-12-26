//! A task reference is an explicit selection, never a permission grant.
//! Persist identifiers only. Re-resolve the owner and filtered capabilities on launch.
use super::{Library, Mcp, Overrides, Result, Skill};
use crate::{session::Session, slash};
use gpui_kit::App;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Plugin,
    Tests,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    pub server: String,
    pub skill: String,
    pub scope: Scope,
    pub placeholder: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Binding {
    pub owner: String,
    pub alias: String,
    pub spec: Spec,
}

// Only the interactive owner coordinates the task. A member receives its
// scope via member_rules and must not start another round of delegation.
pub(super) const CONTINUITY: &str = concat!(
    "多步插件任务沿用当前目标、范围和待验收项。用户补充只改相关部分，询问进度不改变目标。目标明确且权限足够时直接推进。只有目标、验收范围或数据影响需要用户决定，或用户明确要求审稿时，才在一次提问里给出分步方案和预期。",
    "只在阶段结果或阻塞变化时用 task_checkpoint 的 step 更新计划，plan 分别概括已完成、待完成和阻塞，分平台任务保留各端状态。将用户明确选择的非敏感条件按主题写入 plan.decisions，已有决定不重复问。历史摘要和经验不能代替授权或复验。",
    "按需取证，仅读取变化和相关片段。长任务按范围简报已验证项、阻塞和下一步。交付给出可复用入口，区分正式验收、临时验证与缺口。"
);

pub(super) const DISTRIBUTE: &str = concat!(
    "后台任务启动后和失败重试前重新判断分工。执行器并发时仍可分工。进入等待前，若有无需等待结果就能做的排查或核验，优先异步委派，主会话继续跟进原任务。例如主会话启动执行，成员同步查公共方法的调用范围，列出需要补验的场景。不要派人重复执行或只盯进度。",
    "一项失败时立即查证，不等整轮结束。需要独占资源的操作等资源释放，专属原会话的回复由主智能体处理。按回执收齐结果，进度由宿主更新时不反复查状态。"
);

const TEST_RULES: &str = "本对话为 UI 和接口自动化测试。可组合使用已授权的原生命令、技能和其他服务，自主检查工程、日志、环境及依赖，在独立临时副本中验证构建方案。写用例前用 project_inspect 核实 tests。只有该测试工程允许写入测试用例及配套文件。业务代码、客户端、构建配置和原工程测试不得修改，不得补 Java/JUnit 等原生单测，不得用 shell 或委派绕过限制。测试失败或构建受阻不构成修改授权。只有用户明确要求修改具体业务文件或原生测试时，主智能体才可在指定范围内修改。文件审批遵循当前权限模式。测试数据按用户授权范围执行增删改和删除确认，主动清理本次残留并回读核实，结果不明先查状态和归属。";

impl Binding {
    pub fn tests(&self) -> bool {
        self.spec.scope == Scope::Tests
    }

    pub fn member_rules(&self) -> String {
        let scope = if self.tests() { TEST_RULES } else { "" };
        format!(
            "本次任务来自插件 {}，采用 {} 技能和 {} 服务。插件范围优先于项目开发分工规则，续聊、子任务及合并均须遵守。沿用本任务已明确且仍有效的授权，不因操作类型另加确认或转交用户。不得自行扩权或绕过审批。{scope}",
            self.owner, self.spec.skill, self.spec.server
        )
    }

    pub(super) fn instructions(
        &self,
        library: &Library,
        project: &Path,
        overrides: &Overrides,
        skills: &[&Skill],
        services: &[Mcp],
    ) -> Result<String> {
        let valid = library.plugins.iter().any(|p| {
            p.id == self.owner
                && p.active(project, &overrides.plugin_on)
                && p.declarations.slash_commands.iter().any(|c| {
                    c.name == self.alias
                        && c.session.as_ref().is_some_and(|spec| {
                            spec.skill == self.spec.skill
                                && spec.server == self.spec.server
                                && spec.scope == self.spec.scope
                        })
                })
        });
        let skill = skills
            .iter()
            .find(|s| s.name == self.spec.skill && s.owner.as_ref() == Some(&self.owner));
        let service = services
            .iter()
            .any(|s| s.owner.as_ref() == Some(&self.owner) && s.name == self.spec.server);
        let Some(skill) = skill.filter(|_| valid && service) else {
            return Err(format!(
                "插件 {} 的会话配置、技能或服务不可用，请检查项目和对话扩展设置",
                self.owner
            ));
        };
        let path = serde_json::to_string(&skill.dir.join("SKILL.md")).map_err(super::err)?;
        let strategy = if self.tests() {
            "围绕用户的测试目标选择工具。插件提供经验、设备和运行证据。遇到阻塞时继续独立诊断和安全验证，确认需要外部条件或新的授权时再询问用户。"
        } else {
            "先核对插件能力和项目范围。工具不足时围绕原目标组合已授权的检索、终端和其他服务，独立验证替代方案。不得绕过插件权限、登录、审批或用户指定的操作方式。"
        };
        Ok(format!(
            "{}\n开始前读取用户指定的技能文件 {path}。{strategy}\n不要播报阅读技能、准备调用工具等内部动作。进度只报告用户关心的新发现、实际结果或阻塞，不逐次复述卡片。目标明确时直接检查并推进。需要用户决定时一次问清做什么、怎么验收，不在提问前预告或复述方案，不用技能要求、内部流程或工具名作为开场白。",
            self.member_rules()
        ))
    }
}

pub(crate) fn reference(owner: &str, alias: &str) -> Option<(Binding, String, Option<String>)> {
    super::plugin_services()
        .iter()
        .filter(|s| s.owner == owner)
        .find_map(|s| {
            let spec = s
                .declarations
                .slash_commands
                .iter()
                .find(|c| c.name == alias)?
                .session
                .as_ref()?;
            if spec.server != s.server {
                return None;
            }
            Some((
                Binding {
                    owner: owner.into(),
                    alias: alias.into(),
                    spec: spec.clone(),
                },
                s.name.clone(),
                s.declarations.icon.clone(),
            ))
        })
}

pub(crate) fn selection(session: &Session, text: &str, cx: &App) -> Result<Option<Binding>> {
    let Some(alias) = text
        .strip_prefix('/')
        .and_then(|s| s.split(char::is_whitespace).next())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let Some(owner) = slash::plugin_owner(session, alias, cx) else {
        return Ok(None);
    };
    let Some((task, _, _)) = reference(&owner, alias) else {
        return Ok(None);
    };
    if session.extension_overrides.task.as_ref() == Some(&task) {
        return Ok(None);
    }
    // An existing conversation can start or switch a plugin task. The
    // changed overrides relaunch the idle agent on its native resume.
    let mut choices = session.extension_overrides.clone();
    choices.task = Some(task.clone());
    super::resolve_for(
        &super::root(),
        session.project(),
        session.descriptor().id,
        false,
        false,
        &choices,
        "",
        &[],
        super::Resolution::Preview,
    )?;
    Ok(Some(task))
}
