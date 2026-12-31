//! Use the same lifecycle API as the real fleet. Mock snapshots capture VM
//! configuration and state only. The sample payload is copied separately.
use super::{ExecutionBackend, Result};
use serde_json::{json, Value};
use vm_core::{Hypervisor, SnapshotId, VmConfig, VmId, VmState};
use vm_mock::MockHypervisor;

#[derive(Clone)]
struct Sample {
    fixture: &'static str,
    counter: u32,
}

pub struct Simulation {
    hypervisor: MockHypervisor,
    parent: Option<(VmId, Sample)>,
    saved: Option<(SnapshotId, Sample)>,
    forks: u64,
}

impl Default for Simulation {
    fn default() -> Self {
        Self {
            hypervisor: MockHypervisor::lifecycle_only(),
            parent: None,
            saved: None,
            forks: 0,
        }
    }
}

impl ExecutionBackend for Simulation {
    fn prepare(&mut self) -> Result<Value> {
        if self.parent.is_some() || self.saved.is_some() {
            return Err("already prepared".into());
        }
        let id = self.hypervisor.create_vm(&VmConfig::default())?.id;
        self.hypervisor.start(id)?;
        self.parent = Some((
            id,
            Sample {
                fixture: "WarmSeed",
                counter: 0,
            },
        ));
        Ok(json!({"event":"prepare","parent":id.to_string()}))
    }

    fn snapshot(&mut self) -> Result<Value> {
        let (id, sample) = self.parent.take().ok_or("prepare once before snapshot")?;
        let snap = self.hypervisor.snapshot(id)?;
        self.saved = Some((snap, sample));
        self.hypervisor.stop(id)?;
        self.hypervisor.destroy(id)?;
        Ok(json!({"event":"snapshot","snapshot":snap.to_string()}))
    }

    fn scale(&mut self, workers: u8) -> Result<Value> {
        let (snap, seed) = self.saved.as_ref().ok_or("run snapshot before scale")?;
        let mut results = Vec::new();
        for _ in 0..workers {
            let child = self.hypervisor.restore(*snap)?;
            if child.state != VmState::Running {
                return Err("expected a running snapshot".into());
            }
            let mut copy = seed.clone();
            copy.counter += 1;
            results.push(json!({"fork_id":child.id.to_string(),"fixture":copy.fixture,"counter":copy.counter}));
            self.hypervisor.stop(child.id)?;
            self.hypervisor.destroy(child.id)?;
            self.forks += 1;
        }
        Ok(json!({"event":"scale","workers":workers,"results":results}))
    }

    fn status(&self) -> Value {
        json!({"event":"status","guests":self.hypervisor.vm_count(),
            "snapshots":self.hypervisor.snapshot_count(),"forks":self.forks})
    }

    fn stop(&mut self) -> Result<Value> {
        for vm in self.hypervisor.list_vms()? {
            self.hypervisor.destroy(vm.id)?;
        }
        for id in self.hypervisor.list_snapshots()? {
            self.hypervisor.delete_snapshot(id)?;
        }
        self.parent = None;
        self.saved = None;
        Ok(
            json!({"event":"stop","cleaned":self.hypervisor.vm_count()==0 && self.hypervisor.snapshot_count()==0}),
        )
    }
}
