//! Built-in provider implementation.
use super::{
    account::SessionContext, adapter::*, identity::*, resource::*, ErrorCode, MusicResult,
};
use crate::platform::Netease;
use std::{future::Future, sync::Arc, time::Duration};

pub struct NeteaseAdapter {
    pub(super) client: Arc<Netease>,
    descriptor: SourceDescriptor,
    credential_queries: Arc<tokio::sync::Semaphore>,
    credential_playback: Arc<tokio::sync::Semaphore>,
}
impl NeteaseAdapter {
    async fn within_context<T>(
        context: &RequestContext,
        future: impl Future<Output = MusicResult<T>>,
    ) -> MusicResult<T> {
        if context.cancellation.is_cancelled() {
            crate::diagnostics::note("request.cancelled");
            return Err(ErrorCode::Cancelled.into());
        }
        if context
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            crate::diagnostics::note("request.deadline");
            return Err(ErrorCode::DeadlineExceeded.into());
        }
        tokio::pin!(future);
        let deadline = async {
            if let Some(deadline) = context.deadline {
                tokio::time::sleep_until(deadline.into()).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::pin!(deadline);
        let mut checks = tokio::time::interval(Duration::from_millis(10));
        loop {
            tokio::select! {
                biased;
                _ = &mut deadline => {
                    crate::diagnostics::note("request.deadline");
                    return Err(ErrorCode::DeadlineExceeded.into());
                }
                _ = checks.tick() => {
                    if context.cancellation.is_cancelled() {
                        crate::diagnostics::note("request.cancelled");
                        return Err(ErrorCode::Cancelled.into());
                    }
                }
                result = &mut future => return result,
            }
        }
    }
    pub(super) async fn scoped_client(&self, context: &RequestContext) -> MusicResult<Netease> {
        self.scoped_with_budget(context, false).await
    }
    async fn scoped_with_budget(
        &self,
        context: &RequestContext,
        playback: bool,
    ) -> MusicResult<Netease> {
        if context.cancellation.is_cancelled() {
            crate::diagnostics::note("request.cancelled");
            return Err(ErrorCode::Cancelled.into());
        }
        if context
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            crate::diagnostics::note("request.deadline");
            return Err(ErrorCode::DeadlineExceeded.into());
        }
        let budget = if playback {
            &self.credential_playback
        } else {
            &self.credential_queries
        };
        let permit = budget
            .clone()
            .try_acquire_owned()
            .map_err(|_| ErrorCode::RateLimited)?;
        let client = self.client.clone();
        let context = context.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            client.scoped(&context)
        })
        .await
        .map_err(|error| {
            crate::diagnostics::warn("account.scoped.join", &error);
            ErrorCode::Internal
        })?
    }
    async fn invalidate_on_error<T>(
        &self,
        result: MusicResult<T>,
        context: &RequestContext,
    ) -> MusicResult<T> {
        if result
            .as_ref()
            .is_err_and(|error| error.code == ErrorCode::Unauthenticated)
        {
            if let Some(accounts) = &self.client.accounts {
                let _ = accounts
                    .invalidate(context.session.clone())
                    .await
                    .inspect_err(|error| {
                        crate::diagnostics::warn("account.invalidate", error);
                    });
            } else {
                self.client
                    .invalidate_session(context.session.generation)
                    .await;
            }
        }
        result
    }
    pub fn new(client: Arc<Netease>) -> Self {
        Self {
            client,
            credential_queries: Arc::new(tokio::sync::Semaphore::new(4)),
            credential_playback: Arc::new(tokio::sync::Semaphore::new(2)),
            descriptor: SourceDescriptor {
                source: SourceId::try_from("netease".to_owned()).expect("reserved source"),
                display_name: "网易云音乐".into(),
                description: None,
                platforms: [SourceId::try_from("netease".to_owned()).expect("reserved source")]
                    .into(),
                contract_version: super::CONTRACT_VERSION,
                login_methods: Vec::new(),
                share_link_templates: [
                    (
                        EntityKind::Track,
                        "https://music.163.com/#/song?id={id}".into(),
                    ),
                    (
                        EntityKind::Playlist,
                        "https://music.163.com/#/playlist?id={id}".into(),
                    ),
                    (
                        EntityKind::Album,
                        "https://music.163.com/#/album?id={id}".into(),
                    ),
                    (
                        EntityKind::Artist,
                        "https://music.163.com/#/artist?id={id}".into(),
                    ),
                ]
                .into_iter()
                .collect(),
                // Only the implemented optional groups are advertised.
                capabilities: [
                    Capability::Search,
                    Capability::Browse,
                    Capability::Account,
                    Capability::UserLibrary,
                    Capability::Favorites,
                    Capability::PlaylistWrite,
                    Capability::Recommendations,
                    Capability::PrivateFm,
                ]
                .into_iter()
                .collect(),
            },
        }
    }
}
pub fn numeric_id(reference: &EntityRef) -> MusicResult<u64> {
    let id = reference
        .id
        .as_str()
        .parse::<u64>()
        .map_err(|_| ErrorCode::InvalidData)?;
    if id == 0 || id > 9_007_199_254_740_991 || id.to_string() != reference.id.as_str() {
        return Err(ErrorCode::InvalidData.into());
    }
    Ok(id)
}
impl MusicAdapter for NeteaseAdapter {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }
    fn business<'a>(
        &'a self,
        request: &'a super::business::BusinessRequest,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, super::business::BusinessResponse> {
        Box::pin(Self::within_context(context, async move {
            let result = super::netease_business::business(self, request, context).await;
            self.invalidate_on_error(result, context).await
        }))
    }
    fn account<'a>(
        &'a self,
        request: &'a super::business::AccountRequest,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, super::business::AccountOutcome> {
        Box::pin(Self::within_context(context, async move {
            super::netease_business::account(&self.scoped_client(context).await?, request, context)
                .await
        }))
    }
    fn prepare_logout<'a>(
        &'a self,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, LogoutAction> {
        Box::pin(async move {
            let client = Self::within_context(context, self.scoped_client(context)).await?;
            Ok(Box::pin(async move { client.remote_logout().await }) as LogoutAction)
        })
    }
    fn read_track<'a>(
        &'a self,
        reference: &'a EntityRef,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, MusicTrack> {
        Box::pin(Self::within_context(context, async move {
            context.check_reference(reference)?;
            let client = self.scoped_client(context).await?;
            let result = client.song(numeric_id(reference)?).await;
            let track = self.invalidate_on_error(result, context).await?;
            super::netease_business::track(track)
        }))
    }
    fn resolve_playback<'a>(
        &'a self,
        request: &'a ResolveRequest,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, PlaybackResource> {
        Box::pin(Self::within_context(context, async move {
            request.validate(context)?;
            let result = self
                .scoped_with_budget(context, true)
                .await?
                .resolve_resource(
                    numeric_id(&request.track)?,
                    &request.preferred_quality,
                    request.allow_downgrade,
                )
                .await;
            self.invalidate_on_error(result, context).await
        }))
    }
    fn resolve_cover<'a>(
        &'a self,
        request: &'a nons_music_adapter_sdk::cover::CoverRequest,
        context: &'a RequestContext,
    ) -> AdapterFuture<'a, nons_music_adapter_sdk::cover::CoverResource> {
        Box::pin(Self::within_context(context, async move {
            request.validate()?;
            let url = crate::cover::resolve(&request.reference, request.size)
                .ok_or(ErrorCode::InvalidData)?;
            Ok(nons_music_adapter_sdk::cover::CoverResource {
                url,
                headers: Vec::new(),
            })
        }))
    }
}
pub fn session(client: &Netease) -> SessionContext {
    let source = SourceId::try_from("netease".to_owned()).unwrap();
    if let Some(accounts) = &client.accounts {
        return accounts.session();
    }
    SessionContext {
        source,
        account: None,
        generation: client.session_generation(),
    }
}
pub fn reference(id: u64) -> MusicResult<EntityRef> {
    Ok(EntityRef {
        source: SourceId::try_from("netease".to_owned())?,
        kind: EntityKind::Track,
        id: OpaqueId::try_from(id.to_string())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_uses_current_contract_without_populated_cover_hosts() {
        let adapter = NeteaseAdapter::new(Arc::new(Netease::with_cookie(None)));
        let value = serde_json::to_value(MusicAdapter::descriptor(&adapter)).unwrap();
        assert_eq!(value["contractVersion"], 3);
        assert!(value
            .get("coverHosts")
            .is_none_or(|hosts| hosts.as_array().is_some_and(Vec::is_empty)));
    }
}
