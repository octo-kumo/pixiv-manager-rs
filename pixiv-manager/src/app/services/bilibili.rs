use crate::{
    bilibili::{BilibiliApiClient, BilibiliError},
    media::native_id,
};
use pixivj_rs::model::Comments;
/// Fetch a comment page. The comment thread id (`oid`) is carried on the item
/// (`provider_data.comment_oid`); when it is missing (rare: opened from an
/// old library entry) the dynamic is fetched once to recover it.
pub(crate) async fn fetch_comments(
    client: BilibiliApiClient,
    id: u64,
    oid: Option<String>,
    next: u32,
) -> Result<Comments, BilibiliError> {
    let oid = match oid {
        Some(oid) if !oid.is_empty() => oid,
        _ => {
            let illust = client.dynamic(crate::media::native_id(id)).await?;
            illust
                .provider_data
                .and_then(|d| d.comment_oid)
                .ok_or_else(|| BilibiliError::Internal("dynamic has no comment id".into()))?
        }
    };
    client.comments(&oid, next).await
}

pub(crate) async fn set_like(
    client: BilibiliApiClient,
    id: u64,
    liked: bool,
) -> Result<(), BilibiliError> {
    client.set_like(native_id(id), liked).await
}
