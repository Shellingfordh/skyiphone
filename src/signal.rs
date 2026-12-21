use std::future::Future;

#[cfg(unix)]
pub(crate) async fn sigterm_future() -> std::io::Result<impl Future<Output = ()> + Send> {
    let mut sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        let _ = sig.recv().await;
    })
}

#[cfg(not(unix))]
pub(crate) async fn sigterm_future() -> std::io::Result<impl Future<Output = ()> + Send> {
    Ok(std::future::pending::<()>())
}
