use crate::{
    build_process,
    config::Service,
    operation::{Deadline, Failed, Outcome},
};
use std::{thread, time::Duration};

/// ASC and CloudKit share the scoped Apple account. Full RevenueCat discovery
/// can read ASC products; identity-only or catalog-only CLI session reads do not.
pub(crate) fn setup_lane(service: Service) -> Service {
    match service {
        Service::CloudKit | Service::RevenueCat => Service::Asc,
        _ => service,
    }
}

pub(crate) fn label(service: Service) -> &'static str {
    match service {
        Service::Asc => "provider.asc",
        Service::CloudKit => "provider.cloudkit",
        Service::RevenueCat => "provider.revenuecat",
        Service::Sentry => "provider.sentry",
        Service::PostHog => "provider.posthog",
        Service::Cloudflare => "provider.cloudflare",
        Service::OpenAso => "provider.openaso",
    }
}

/// Schedule small, independent read lanes onto a bounded number of workers.
/// Every lane stays on one worker; no shared tool session runs simultaneously.
/// Recompute the fair time share as each read finishes so short reads hand back
/// unused time and a stalled lane cannot spend the wall budget of queued work.
pub(crate) fn read<T: Send>(
    services: &[Service],
    jobs: u8,
    wall: Deadline,
    lane: impl Fn(Service) -> Service,
    observe: impl Fn(Service, Deadline) -> Outcome<T> + Sync,
) -> Outcome<Vec<Outcome<T>>> {
    if services.is_empty() {
        return Ok(Vec::new());
    }
    let _signals = build_process::Signals::install()?;
    let worker = |tasks: Vec<(usize, Service)>| {
        let total = tasks.len();
        tasks
            .into_iter()
            .enumerate()
            .map(|(position, (ordinal, service))| {
                let _phase = crate::profile::phase(label(service));
                let result = if build_process::cancelled() {
                    Err(Failed::new(
                        "cancelled",
                        "Provider discovery was cancelled.",
                    ))
                } else {
                    wall.left().and_then(|left| {
                        let limit =
                            (left / (total - position) as u32).min(Duration::from_secs(180));
                        observe(service, wall.capped(limit))
                    })
                };
                (ordinal, result)
            })
            .collect::<Vec<_>>()
    };
    if jobs == 1 || services.len() == 1 {
        return Ok(worker(services.iter().copied().enumerate().collect())
            .into_iter()
            .map(|(_, result)| result)
            .collect());
    }

    let mut groups = Vec::<(Service, Vec<(usize, Service)>)>::new();
    for (ordinal, &service) in services.iter().enumerate() {
        let key = lane(service);
        if let Some((_, tasks)) = groups.iter_mut().find(|(group, _)| *group == key) {
            tasks.push((ordinal, service));
        } else {
            groups.push((key, vec![(ordinal, service)]));
        }
    }
    groups.sort_by_key(|(_, tasks)| std::cmp::Reverse(tasks.len()));
    let mut workers = vec![Vec::new(); usize::from(jobs).min(groups.len())];
    for (_, tasks) in groups {
        workers
            .iter_mut()
            .min_by_key(|w| w.len())
            .unwrap()
            .extend(tasks);
    }
    for tasks in &mut workers {
        tasks.sort_unstable_by_key(|(ordinal, _)| *ordinal);
    }
    let mut ordered = thread::scope(|scope| {
        let mut lanes = workers.into_iter();
        let local = lanes.next().unwrap();
        let threads = lanes
            .map(|tasks| scope.spawn(|| worker(tasks)))
            .collect::<Vec<_>>();
        let mut results = worker(local);
        for thread in threads {
            results.extend(thread.join().unwrap());
        }
        results
    });
    ordered.sort_unstable_by_key(|(ordinal, _)| *ordinal);
    Ok(ordered.into_iter().map(|(_, result)| result).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Condvar, Mutex},
        time::Instant,
    };

    const SERVICES: [Service; 6] = [
        Service::Asc,
        Service::CloudKit,
        Service::RevenueCat,
        Service::Sentry,
        Service::PostHog,
        Service::Cloudflare,
    ];

    #[test]
    fn shared_apple_lane_stays_serial_without_delaying_independent_providers() {
        let gate = (Mutex::new(0), Condvar::new());
        let overlap = || {
            let mut entered = gate.0.lock().unwrap();
            *entered += 1;
            gate.1.notify_all();
            let (entered, _) = gate
                .1
                .wait_timeout_while(entered, Duration::from_secs(1), |n| *n < 2)
                .unwrap();
            assert_eq!(*entered, 2, "independent discovery lanes did not overlap");
        };
        let apple = Mutex::new(Vec::new());
        let results = read(
            &SERVICES,
            2,
            Deadline(Instant::now() + Duration::from_secs(3)),
            setup_lane,
            |s, _| {
                if setup_lane(s) == Service::Asc {
                    apple.lock().unwrap().push(s);
                }
                match s {
                    Service::Asc => {
                        overlap();
                        Err(Failed::new("timeout", "Slow fixture"))
                    }
                    Service::CloudKit => {
                        Err(Failed::blocked("provider_access_denied", "Denied fixture"))
                    }
                    Service::RevenueCat => Err(Failed::blocked(
                        "revenuecat_rate_limited",
                        "Rate limit fixture",
                    )),
                    Service::Sentry => {
                        overlap();
                        Ok(s)
                    }
                    Service::PostHog => Err(Failed::blocked(
                        "posthog_credentials_missing",
                        "Unavailable fixture",
                    )),
                    _ => Ok(s),
                }
            },
        )
        .unwrap();
        let outcomes: Vec<_> = results
            .into_iter()
            .map(|row| row.map_err(|e| e.code))
            .collect();
        assert_eq!(
            outcomes,
            [
                Err("timeout"),
                Err("provider_access_denied"),
                Err("revenuecat_rate_limited"),
                Ok(Service::Sentry),
                Err("posthog_credentials_missing"),
                Ok(Service::Cloudflare)
            ]
        );
        assert_eq!(*apple.lock().unwrap(), SERVICES[..3]);
    }

    #[test]
    fn serial_discovery_reserves_time_for_the_next_provider() {
        let start = Instant::now();
        let wall = Deadline(start + Duration::from_secs(2));
        let results = read(
            &[Service::Asc, Service::Sentry],
            1,
            wall,
            setup_lane,
            |s, deadline| {
                if s == Service::Asc {
                    assert!(deadline.0 < wall.0);
                    Err(Failed::new("timeout", "Slow fixture"))
                } else {
                    deadline.left().map(|_| s)
                }
            },
        )
        .unwrap();
        assert_eq!(results[0].as_ref().unwrap_err().code, "timeout");
        assert_eq!(results[1].as_ref().unwrap(), &Service::Sentry);
    }

    #[test]
    #[ignore = "explicit timing fixture, no live provider sessions"]
    fn serial_parallel_fixture_benchmark() {
        let mut samples = [Vec::new(), Vec::new()];
        for repeat in 0..7 {
            for jobs in if repeat % 2 == 0 { [1, 2] } else { [2, 1] } {
                let start = Instant::now();
                let reads = std::sync::atomic::AtomicUsize::new(0);
                let results = read(
                    &SERVICES,
                    jobs,
                    Deadline(start + Duration::from_secs(2)),
                    setup_lane,
                    |s, _| {
                        reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        thread::sleep(Duration::from_millis(if s == Service::Asc {
                            40
                        } else {
                            20
                        }));
                        Ok(s)
                    },
                )
                .unwrap();
                assert_eq!(
                    results.into_iter().collect::<Outcome<Vec<_>>>().unwrap(),
                    SERVICES
                );
                assert_eq!(reads.into_inner(), SERVICES.len());
                samples[usize::from(jobs - 1)].push(start.elapsed().as_millis());
            }
        }
        for (i, sample) in samples.iter_mut().enumerate() {
            sample.sort_unstable();
            println!(
                "jobs={} n={} wall_ms median={} min={} max={} provider_reads=6 subprocesses=0 observed_http=0 retries=0 failures=0",
                i + 1,
                sample.len(),
                sample[sample.len() / 2],
                sample[0],
                sample[sample.len() - 1]
            );
        }
    }
}
