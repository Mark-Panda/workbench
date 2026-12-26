use std::time::Duration;

use anyhow::{Context, Result};
use aws_config::Region;
use aws_credential_types::Credentials;
use aws_sdk_s3::config::Builder as S3ConfigBuilder;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::Client;

use crate::config::AppConfig;
use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end_inclusive: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ObjectBytes {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub content_range: Option<String>,
    pub is_partial: bool,
}

#[derive(Clone)]
pub struct ObjectStorage {
    client: Client,
    bucket: String,
}

impl ObjectStorage {
    pub fn from_config(config: &AppConfig) -> Self {
        let creds = Credentials::new(
            config.s3_access_key.clone(),
            config.s3_secret_key.clone(),
            None,
            None,
            "workbench-local-env",
        );

        let s3_conf = S3ConfigBuilder::new()
            .behavior_version_latest()
            .region(Region::new(config.s3_region.clone()))
            .endpoint_url(config.s3_endpoint.clone())
            .credentials_provider(creds)
            .force_path_style(true)
            .build();

        let client = Client::from_conf(s3_conf);
        Self {
            client,
            bucket: config.s3_bucket.clone(),
        }
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// 幂等初始化私有桶（本地 MinIO 启动后调用；默认私有，不设置匿名读策略）。
    pub async fn ensure_private_bucket(&self) -> Result<()> {
        match self.client.head_bucket().bucket(&self.bucket).send().await {
            Ok(_) => Ok(()),
            Err(SdkError::ServiceError(err)) if err.raw().status().as_u16() == 404 => {
                self.client
                    .create_bucket()
                    .bucket(&self.bucket)
                    .send()
                    .await
                    .with_context(|| format!("failed to create bucket '{}'", self.bucket))?;
                Ok(())
            }
            Err(err) => {
                // MinIO may return 404 or NoSuchBucket depending on version; try create_bucket on error
                let create_res = self
                    .client
                    .create_bucket()
                    .bucket(&self.bucket)
                    .send()
                    .await;
                match create_res {
                    Ok(_) => Ok(()),
                    Err(create_err) => {
                        let msg = format!("{create_err}");
                        if msg.contains("BucketAlreadyOwnedByYou")
                            || msg.contains("BucketAlreadyExists")
                        {
                            Ok(())
                        } else {
                            Err(anyhow::anyhow!(
                                "failed to verify/create bucket '{}': head={err}; create={create_err}",
                                self.bucket
                            ))
                        }
                    }
                }
            }
        }
    }

    pub async fn put_object(&self, key: &str, bytes: Vec<u8>, content_type: &str) -> Result<()> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type(content_type)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .with_context(|| format!("failed to put object '{key}'"))?;
        Ok(())
    }

    /// 签发短时 S3 Presigned PUT URL（03 §3.3 / 04 §1.1 存储面边缘直传，避免媒体与截图穿过控制网关）。
    pub async fn presign_put_object(
        &self,
        key: &str,
        content_type: &str,
        ttl_seconds: u64,
    ) -> Result<String, AppError> {
        let presign_cfg =
            PresigningConfig::expires_in(Duration::from_secs(ttl_seconds.clamp(60, 1800)))
                .map_err(|e| AppError::Internal(anyhow::anyhow!("invalid presign ttl: {e}")))?;
        let presigned = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .content_type(content_type)
            .presigned(presign_cfg)
            .await
            .map_err(|e| AppError::ServiceUnavailable(format!("failed to presign S3 PUT: {e}")))?;
        Ok(presigned.uri().to_string())
    }

    pub async fn get_object(
        &self,
        key: &str,
        expected_size: Option<u64>,
        range: Option<ByteRange>,
    ) -> Result<ObjectBytes, AppError> {
        let mut req = self.client.get_object().bucket(&self.bucket).key(key);

        if let Some(r) = range {
            if let Some(total) = expected_size {
                if total == 0 || r.start >= total {
                    return Err(AppError::InvalidRange);
                }
                if let Some(end) = r.end_inclusive {
                    if end < r.start {
                        return Err(AppError::InvalidRange);
                    }
                }
            }
            let header = match r.end_inclusive {
                Some(end) => format!("bytes={}-{}", r.start, end),
                None => format!("bytes={}-", r.start),
            };
            req = req.range(header);
        }

        let resp = req.send().await.map_err(|err| {
            if let SdkError::ServiceError(ref svc) = err {
                let status = svc.raw().status().as_u16();
                if status == 404 {
                    return AppError::NotFound;
                }
                if status == 416 {
                    return AppError::InvalidRange;
                }
            }
            AppError::ServiceUnavailable("object storage unavailable".to_string())
        })?;

        let content_type = resp
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();
        let content_range = resp.content_range().map(|s| s.to_string());
        let is_partial = content_range.is_some();

        let body = resp.body.collect().await.map_err(|_| {
            AppError::ServiceUnavailable("failed reading object stream".to_string())
        })?;

        Ok(ObjectBytes {
            bytes: body.into_bytes().to_vec(),
            content_type,
            content_range,
            is_partial,
        })
    }
}
