//! pg_cron jobs: a declared `job` owns the role's job of its name, and with
//! `manage_jobs` the role's named jobs are exactly the declared ones.

use nautilus_schema::ir::{JobIr, SchemaIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::functions::normalize_body;
use crate::jobs::LiveJob;
use crate::live::LiveSchema;

impl DiffAccumulator {
    /// Schedule the declared jobs pg_cron lacks, change the ones that differ
    /// and, with `manage_jobs`, unschedule the undeclared named ones. Only
    /// the jobs that run in the inspected database are compared.
    pub(super) fn diff_jobs(&mut self, live: &LiveSchema, target: &SchemaIr) {
        if self.provider != DatabaseProvider::Postgres {
            return;
        }
        let manage = target
            .datasource
            .as_ref()
            .is_some_and(|datasource| datasource.manage_jobs);
        for declared in &target.jobs {
            match live
                .jobs
                .iter()
                .find(|job| job.local_name() == Some(declared.name.as_str()))
            {
                None => self.changes.push(Change::JobAdded {
                    job: declared.clone(),
                }),
                Some(current) if !same_job(current, declared) => {
                    self.changes.push(Change::JobChanged {
                        from: current.clone(),
                        to: declared.clone(),
                    });
                }
                Some(_) => {}
            }
        }
        if !manage {
            return;
        }
        for current in &live.jobs {
            let Some(name) = current.local_name() else {
                continue;
            };
            if !target.jobs.iter().any(|declared| declared.name == name) {
                self.changes.push(Change::JobDropped {
                    job: current.clone(),
                });
            }
        }
    }
}

/// The schedule as pg_cron stores it, the command without its layout, and
/// whether the job runs.
fn same_job(current: &LiveJob, declared: &JobIr) -> bool {
    current.schedule == declared.schedule
        && normalize_body(&current.command) == normalize_body(&declared.command)
        && current.active == declared.active
}
