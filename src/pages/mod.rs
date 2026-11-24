//! 中间区域的功能页和右侧栏的面板，一个文件一块：这块界面的状态、操作和渲染都在里面
mod appearance;
mod disk;
mod docker;
mod files;
mod overview;
mod ports;
mod processes;
mod services;

pub(crate) use disk::DiskPanel;
pub(crate) use docker::Containers;
pub(crate) use files::Files;
pub(crate) use overview::Overview;
pub(crate) use ports::{FwdEntry, FwdStatus};
pub(crate) use processes::{Procs, sort_procs};
pub(crate) use services::Services;
