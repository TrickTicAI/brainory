use super::*;
use memory_protocol::memory::{
    providers::{generation::Readiness, Assignment, Policy, Readiness as SurfaceReadiness},
    Fence,
};
pub(super) fn job(mode: Mode) -> &'static str {
    match mode {
        Mode::Reflection => "memory.reflect",
        Mode::Entities => "memory.entities",
        Mode::Usefulness => "memory.usefulness_judge",
        Mode::PromotionAudit => "memory.auto_promotion_audit",
        _ => "memory.consolidate",
    }
}
impl Providers {
    pub fn with_generation_workers(
        mut self,
        registry: &crate::memory::jobs::registry::Registry,
    ) -> Self {
        self.generation_workers = registry
            .available()
            .into_iter()
            .map(str::to_owned)
            .collect();
        self
    }
    pub(in crate::memory::providers) fn generation_readiness(
        &self,
        surfaces: &[SurfaceReadiness],
        fence: &Fence,
        policies: &[Policy],
        automatic_grading: bool,
    ) -> Vec<Readiness> {
        Mode::ALL.into_iter().map(|mode| {
            let s=surfaces.iter().find(|s|s.surface==mode.surface()).expect("complete surface registry");
            let adapter=if let Assignment::Model{selection:m}=&s.active { self.adapters.get(&m.provider).map(|p|(p,m)) } else { None };
            let supported=adapter.is_some_and(|(p,m)|p.generation_modes(m).contains(&mode));
            let worker=self.generation_workers.iter().any(|k|k==job(mode));
            let budget=policies.len()==2 && policies.iter().all(|p|p.limits.timeout_ms>=mode.timeout_floor_ms());
            let switched_off = mode == Mode::Usefulness && !automatic_grading;
            let (state,message,action)=if switched_off {
                ("switched_off","Automatic usefulness grading is switched off.","Enable automatic usefulness grading to resume.")
            } else if !supported {
                ("mode_unavailable","This mode cannot run with the current model configuration.","Choose a compatible model, confirm its price and output limits, then test this mode.")
            } else if !worker {
                ("worker_unavailable","The model is configured but this memory worker mode is not installed.","Complete the worker setup step before enabling learning.")
            } else if !budget {
                ("timeout_policy","The configured timeout is below this mode's required invocation floor.","Review both tenant and project timeout budgets.")
            } else if s.state=="ready" {
                ("ready","The mode passed its synthetic connection check and has an installed worker.","Review limits and retention policy before running memory work.")
            } else { (s.state.as_str(),s.message.as_str(),s.next_action.as_str()) };
            Readiness{mode,surface:mode.surface(),title:mode.title().into(),schema_revision:mode.schema_revision().into(),
                required:!switched_off && !mode.recall_time() && fence.mode==memory_protocol::memory::Mode::Learn,state:state.into(),message:message.into(),next_action:action.into(),checked_at:s.checked_at.clone(),
                timeout_floor_ms:mode.timeout_floor_ms(),retention:adapter.and_then(|(p,m)|p.generation_retention(m))}
        }).collect()
    }
}
