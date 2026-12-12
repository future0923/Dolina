//! An AppContainer confines files and the network; a job object stops Node
//! from starting other programs and ends it when this process goes away.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, FreeSid, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES,
    SID_AND_ATTRIBUTES, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

use crate::Rules;

const SE_GROUP_ENABLED: u32 = 0x4;
/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`.
const ALREADY_EXISTS: i32 = 0x800700B7_u32 as i32;
/// `internetClient` and `privateNetworkClientServer`.
const NETWORK_CAPABILITIES: [&str; 2] = ["S-1-15-3-1", "S-1-15-3-3"];

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn last_error(what: &str) -> String {
    format!("{what}失败（{}）", unsafe { GetLastError() })
}

/// Owns a SID allocated by Windows.
struct Sid { sid: PSID, local: bool }

impl Drop for Sid {
    fn drop(&mut self) {
        unsafe { if self.local { LocalFree(self.sid); } else { FreeSid(self.sid); } }
    }
}

/// Container names allow at most 64 characters.
pub fn container_name(rules: &Rules) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in rules.name.bytes().chain(rules.data.to_string_lossy().bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    format!("peregrine.worker.{hash:016x}")
}

fn container(rules: &Rules) -> Result<Sid, String> {
    let name = wide(container_name(rules));
    let display = wide(format!("Peregrine 插件 {}", rules.name.chars().take(40).collect::<String>()));
    let mut sid: PSID = null_mut();
    let created = unsafe { CreateAppContainerProfile(name.as_ptr(), display.as_ptr(), display.as_ptr(), null(), 0, &mut sid) };
    if created == ALREADY_EXISTS {
        let derived = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        if derived < 0 { return Err(format!("找不到插件的隔离容器（{derived:#x}）")); }
    } else if created < 0 {
        return Err(format!("建不了插件的隔离容器（{created:#x}）"));
    }
    Ok(Sid { sid, local: false })
}

/// Adds one allow entry for the container to `path`, keeping the rest.
fn grant(path: &Path, sid: PSID, access: u32, directory: bool) -> Result<(), String> {
    let name = wide(path);
    let mut old: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut old, null_mut(), &mut descriptor)
    };
    if status != ERROR_SUCCESS { return Err(format!("读不了 {} 的权限（{status}）", path.display())); }
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: if directory { SUB_CONTAINERS_AND_OBJECTS_INHERIT } else { NO_INHERITANCE },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: sid.cast(),
        },
    };
    let mut new: *mut ACL = null_mut();
    let status = unsafe { SetEntriesInAclW(1, &entry, old, &mut new) };
    let result = if status != ERROR_SUCCESS {
        Err(format!("改不了 {} 的权限（{status}）", path.display()))
    } else {
        let status = unsafe {
            SetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), new, null())
        };
        unsafe { LocalFree(new.cast()); }
        if status == ERROR_SUCCESS { Ok(()) } else { Err(format!("改不了 {} 的权限（{status}）", path.display())) }
    };
    unsafe { LocalFree(descriptor); }
    result
}

fn capabilities(network: bool) -> Result<Vec<Sid>, String> {
    if !network { return Ok(vec![]); }
    NETWORK_CAPABILITIES.iter().map(|text| {
        let mut sid: PSID = null_mut();
        if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut sid) } == 0 { return Err(last_error("读取网络能力")); }
        Ok(Sid { sid, local: true })
    }).collect()
}

/// Ends with `KILL_ON_JOB_CLOSE`: when this process exits or is killed, so is Node.
fn job(process: bool) -> Result<HANDLE, String> {
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() { return Err(last_error("建立 Job 对象")); }
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | if process { 0 } else { JOB_OBJECT_LIMIT_ACTIVE_PROCESS };
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    let set = unsafe {
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32)
    };
    if set == 0 { unsafe { CloseHandle(job); } return Err(last_error("设置 Job 对象")); }
    Ok(job)
}

/// `KEY=value\0...\0\0`, this process's environment with the temporary directory.
fn environment(temp: &Path) -> Vec<u16> {
    let mut block = Vec::new();
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(key, _)| !["TEMP", "TMP", "TMPDIR"].iter().any(|name| key.eq_ignore_ascii_case(name)))
        .collect();
    vars.push(("TEMP".into(), temp.into()));
    vars.push(("TMP".into(), temp.into()));
    vars.push(("TMPDIR".into(), temp.into()));
    vars.sort_by_key(|(key, _)| key.to_ascii_uppercase());
    for (key, value) in vars {
        block.extend(key.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

fn quote(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

pub(crate) fn run(rules: &Rules) -> Result<i32, String> {
    let sid = container(rules)?;
    let node = rules.temp.join("node.exe");
    let temp = rules.temp.join("scratch");
    std::fs::create_dir(&temp).map_err(|error| format!("创建临时目录失败（{error}）"))?;
    std::fs::copy(&rules.node, &node).map_err(|error| format!("复制 Node 失败（{error}）"))?;
    grant(&rules.package, sid.sid, FILE_GENERIC_READ | FILE_GENERIC_EXECUTE, true)?;
    grant(&rules.temp, sid.sid, FILE_GENERIC_READ | FILE_GENERIC_EXECUTE, true)?;
    grant(&node, sid.sid, FILE_GENERIC_READ | FILE_GENERIC_EXECUTE, false)?;
    grant(&rules.data, sid.sid, FILE_ALL_ACCESS, true)?;
    grant(&temp, sid.sid, FILE_ALL_ACCESS, true)?;
    let rules = Rules { node, temp, ..rules.clone() };
    let network = capabilities(rules.network)?;
    let mut granted: Vec<SID_AND_ATTRIBUTES> = network.iter().map(|sid| SID_AND_ATTRIBUTES { Sid: sid.sid, Attributes: SE_GROUP_ENABLED }).collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: sid.sid,
        Capabilities: if granted.is_empty() { null_mut() } else { granted.as_mut_ptr() },
        CapabilityCount: granted.len() as u32,
        Reserved: 0,
    };
    let handles: Vec<HANDLE> = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].iter()
        .map(|which| unsafe { GetStdHandle(*which) }).collect();
    for handle in &handles {
        if unsafe { SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 { return Err(last_error("传递标准输入输出")); }
    }

    let mut size = 0usize;
    unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size); }
    let mut buffer = vec![0u8; size];
    let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
    if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) } == 0 { return Err(last_error("准备进程属性")); }
    let attributes = (|| {
        if unsafe { UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            (&raw const security).cast::<c_void>(), size_of::<SECURITY_CAPABILITIES>(), null_mut(), null()) } == 0 {
            return Err(last_error("设置隔离容器"));
        }
        if unsafe { UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast::<c_void>(), size_of_val(handles.as_slice()), null_mut(), null()) } == 0 {
            return Err(last_error("设置标准输入输出"));
        }
        Ok(())
    })();
    let result = attributes.and_then(|()| start(&rules, list, &handles));
    unsafe { DeleteProcThreadAttributeList(list); }
    result
}

fn start(rules: &Rules, list: LPPROC_THREAD_ATTRIBUTE_LIST, handles: &[HANDLE]) -> Result<i32, String> {
    let job = job(rules.process)?;
    let mut info: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = handles[0];
    info.StartupInfo.hStdOutput = handles[1];
    info.StartupInfo.hStdError = handles[2];
    info.lpAttributeList = list;
    let program = wide(&rules.node);
    let mut command = wide(format!("{} {}", quote(&rules.node), quote(&rules.entry)));
    let environment = environment(&rules.temp);
    let directory = wide(&rules.package);
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = unsafe {
        CreateProcessW(program.as_ptr(), command.as_mut_ptr(), null(), null(), 1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment.as_ptr().cast(), directory.as_ptr(), &info.StartupInfo, &mut process)
    };
    if created == 0 {
        let error = last_error("启动 Node");
        unsafe { CloseHandle(job); }
        return Err(error);
    }
    if unsafe { AssignProcessToJobObject(job, process.hProcess) } == 0 {
        let error = last_error("把 Node 放进 Job 对象");
        unsafe { TerminateProcess(process.hProcess, 121); CloseHandle(process.hThread); CloseHandle(process.hProcess); CloseHandle(job); }
        return Err(error);
    }
    if unsafe { ResumeThread(process.hThread) } == u32::MAX {
        let error = last_error("恢复 Node 进程");
        unsafe { CloseHandle(process.hThread); CloseHandle(process.hProcess); CloseHandle(job); }
        return Err(error);
    }
    unsafe { CloseHandle(process.hThread); }
    let mut code = 1u32;
    let waited = unsafe { WaitForSingleObject(process.hProcess, INFINITE) };
    if waited == WAIT_OBJECT_0 { unsafe { GetExitCodeProcess(process.hProcess, &mut code); } }
    unsafe { CloseHandle(process.hProcess); CloseHandle(job); }
    Ok(code as i32)
}
