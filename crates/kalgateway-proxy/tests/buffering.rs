#[tokio::test]
async fn chunked_buffering_checks_the_running_total() {
    use axum::body::Bytes;
    use kalgateway_provider::{collect_body, UpstreamError};
    let stream = || {
        Box::pin(futures_util::stream::iter(vec![
            Ok(Bytes::from_static(b"12")),
            Ok(Bytes::from_static(b"345")),
        ])) as kalgateway_provider::BoxStream
    };
    assert!(matches!(
        collect_body(stream(), 4).await,
        Err(UpstreamError::TooLarge)
    ));
    assert_eq!(collect_body(stream(), 5).await.unwrap(), "12345");
}
