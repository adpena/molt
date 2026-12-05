//! Provider observations staged alongside a resident source revision.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use molt_discovery::closed_world::program::{ProgramProviderReads, SourceAdmission};

use super::{Input, wire};

#[derive(Clone, Default)]
pub(super) struct ResolverReads(BTreeMap<String, BTreeMap<String, wire::ProgramProviderAnswer>>);

impl ResolverReads {
    pub(super) fn advance<'a, 'b>(
        &'a self,
        source: impl Fn(&str) -> Option<&'b Input>,
        sources_changed: bool,
        requested: impl Fn(&wire::ProgramProviderQuery) -> bool,
        delta: Option<&wire::ProgramResolverDelta>,
    ) -> Result<Cow<'a, Self>, String> {
        if delta.is_none() && (!sources_changed || self.0.is_empty()) {
            return Ok(Cow::Borrowed(self));
        }
        let mut retained = self.clone();
        let mut edited = BTreeSet::new();
        if let Some(delta) = delta {
            for query in &delta.withdrawn {
                let rows = retained.0.get_mut(&query.importer);
                if !edited.insert(coordinate(query))
                    || rows.is_none_or(|rows| {
                        if rows
                            .get(&query.name)
                            .is_none_or(|answer| answer.query != *query)
                        {
                            return true;
                        }
                        rows.remove(&query.name);
                        false
                    })
                {
                    return Err("resolver withdrawal does not name an admitted query".into());
                }
            }
            for answer in &delta.answers {
                let key = coordinate(&answer.query);
                let prior = self.0.get(key.0).and_then(|rows| rows.get(key.1));
                if (!requested(&answer.query)
                    && prior.is_none_or(|prior| prior.query != answer.query))
                    || !edited.insert(key)
                    || !valid(answer, &source)
                {
                    return Err("resolver answer has stale source custody or invalid status".into());
                }
                retained
                    .0
                    .entry(key.0.into())
                    .or_default()
                    .insert(key.1.into(), answer.clone());
            }
        }
        if sources_changed {
            retained.0.retain(|_, rows| {
                rows.retain(|_, answer| valid(answer, &source));
                !rows.is_empty()
            });
        }
        Ok(Cow::Owned(retained))
    }

    pub(super) fn catalog<'a>(
        &self,
        source: impl Fn(&str) -> Option<&'a Input>,
    ) -> ProgramProviderReads {
        self.0
            .iter()
            .filter_map(|(importer, rows)| {
                if rows.is_empty() {
                    return None;
                }
                let importer = source(importer).expect("admitted importer").id;
                let reads = rows
                    .iter()
                    .map(|(name, answer)| {
                        let status = match answer.status {
                            wire::ProgramProviderStatus::ObservedAbsent => {
                                SourceAdmission::ObservedAbsent
                            }
                            wire::ProgramProviderStatus::RuntimeOnly => {
                                SourceAdmission::RuntimeOnly
                            }
                            wire::ProgramProviderStatus::PolicyExcluded => {
                                SourceAdmission::PolicyExcluded
                            }
                            wire::ProgramProviderStatus::Source => {
                                let name =
                                    answer.provider.as_deref().expect("validated provider name");
                                SourceAdmission::Admitted(
                                    source(name).expect("admitted provider").id,
                                )
                            }
                        };
                        (Box::<str>::from(name.as_str()), status)
                    })
                    .collect();
                Some((importer, reads))
            })
            .collect()
    }
}

fn coordinate(query: &wire::ProgramProviderQuery) -> (&str, &str) {
    (&query.importer, &query.name)
}

fn valid<'a>(
    answer: &wire::ProgramProviderAnswer,
    source: &impl Fn(&str) -> Option<&'a Input>,
) -> bool {
    !answer.query.name.is_empty()
        && answer.query.resolver_context.is_some()
        && source(&answer.query.importer).is_some_and(|input| {
            input.key == answer.query.source_key
                && input.resolver_context == answer.query.resolver_context
        })
        && match (
            answer.status,
            &answer.provider,
            &answer.provider_source_key,
            &answer.provider_context,
        ) {
            (wire::ProgramProviderStatus::Source, Some(provider), Some(key), Some(context)) => {
                source(provider).is_some_and(|input| {
                    &input.key == key && input.resolver_context.as_ref() == Some(context)
                })
            }
            (
                wire::ProgramProviderStatus::ObservedAbsent
                | wire::ProgramProviderStatus::RuntimeOnly
                | wire::ProgramProviderStatus::PolicyExcluded,
                None,
                None,
                None,
            ) => true,
            _ => false,
        }
}
