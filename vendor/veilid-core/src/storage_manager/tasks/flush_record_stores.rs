use super::*;
use stop_token::future::FutureExt as _;

impl StorageManager {
    // Flush record stores to disk, remove dead records and apply the storage budget
    #[cfg_attr(
        feature = "instrument",
        instrument(level = "trace", target = "stor", skip_all, err)
    )]
    pub(super) async fn flush_record_stores_task_routine(
        &self,
        stop_token: StopToken,
        _last_ts: Timestamp,
        _cur_ts: Timestamp,
    ) -> EyreResult<()> {
        // Dropping a waiting flush when the task stops is safe. A commit that already started
        // runs on its own task, and shutdown flushes both stores again.
        if let Ok(local_record_store) = self.get_local_record_store() {
            match local_record_store
                .flush()
                .timeout_at(stop_token.clone())
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    veilid_log!(self error "Error flushing local record store during flush task: {}", e);
                }
                Err(_) => return Ok(()),
            }
        }
        if let Ok(remote_record_store) = self.get_remote_record_store() {
            match remote_record_store
                .flush()
                .timeout_at(stop_token.clone())
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    veilid_log!(self error "Error flushing remote record store during flush task: {}", e);
                }
                Err(_) => return Ok(()),
            }
        }
        match self.update_storage_limits().await {
            Ok(_) => self.storage_limits_stale.store(false, Ordering::Release),
            Err(e) => {
                if self.storage_limits_stale.swap(true, Ordering::AcqRel) {
                    veilid_log!(self debug "Unable to update the remote record store's limit: {}", e);
                } else {
                    veilid_log!(self warn "Unable to update the remote record store's limit, which stays as it was: {}", e);
                }
            }
        }
        Ok(())
    }
}
