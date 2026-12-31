//! Responses HTTP 正文接收，在已鉴权的上传过程中预计算长字段摘要

use std::{borrow::Cow, sync::Arc};

use axum::{
    body::{Body, Bytes},
    http::HeaderMap,
};
use gateway_protocol::request::{JsonBodyBuffer, StringDigests};
use http_body::Body as _;
use http_body_util::BodyExt as _;
use zstd::stream::raw::{DParameter, Decoder, Operation as _};

use super::{
    error::RequestDecodeError,
    request::{MAX_ZSTD_WINDOW_LOG, RequestEncoding},
};

type Received = (Bytes, Option<Arc<StringDigests>>);

pub(super) async fn receive(
    mut body: Body,
    headers: &HeaderMap,
    limit: usize,
) -> Result<Received, RequestDecodeError> {
    // 鉴权通过后先检查编码，避免等待或缓存无法处理的上传
    let encoding = RequestEncoding::from_headers(headers)?;
    let upper = body
        .size_hint()
        .upper()
        .and_then(|n| usize::try_from(n).ok());
    if matches!(encoding, RequestEncoding::Gzip | RequestEncoding::Deflate)
        || (encoding == RequestEncoding::Identity && upper.is_some_and(|n| n < 128 * 1024))
    {
        let bytes = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|_| RequestDecodeError::MalformedJson)?;
        return decode_buffered(bytes, encoding, limit);
    }

    let mut output = JsonBodyBuffer::default();
    let mut decoder = None;
    let mut encoded_bytes = 0usize;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame
            .map_err(|_| RequestDecodeError::MalformedJson)?
            .into_data()
        else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        encoded_bytes = encoded_bytes.saturating_add(data.len());
        if decoder.is_none() && output.is_empty() {
            // 单帧没有可重叠的上传时间，直接复用已有正文
            if body.is_end_stream() {
                return decode_buffered(data, encoding, limit);
            }
            if encoding == RequestEncoding::Zstd {
                decoder = Some(Zstd::new()?);
            }
        }
        if let Some(decoder) = &mut decoder {
            decoder.push(&data, &mut output, limit)?;
        } else {
            // 只限制未压缩正文的扩容幅度，不按声明长度提前分配或拒绝实际收到的数据
            let capacity = upper.filter(|&n| n >= encoded_bytes).unwrap_or(usize::MAX);
            output.append(&data, capacity);
        }
    }
    if decoder.is_some_and(|decoder| !decoder.finished) {
        return Err(RequestDecodeError::MalformedJson);
    }
    Ok(output.finish())
}

fn decode_buffered(
    bytes: Bytes,
    encoding: RequestEncoding,
    limit: usize,
) -> Result<Received, RequestDecodeError> {
    let decoded = match encoding.decompress(&bytes, limit)? {
        Cow::Owned(decoded) => Bytes::from(decoded),
        Cow::Borrowed(_) => bytes,
    };
    Ok((decoded, None))
}

struct Zstd {
    decoder: Decoder<'static>,
    finished: bool,
}

impl Zstd {
    fn new() -> Result<Self, RequestDecodeError> {
        let mut decoder = Decoder::new().map_err(|_| RequestDecodeError::MalformedJson)?;
        decoder
            .set_parameter(DParameter::WindowLogMax(MAX_ZSTD_WINDOW_LOG))
            .map_err(|_| RequestDecodeError::MalformedJson)?;
        Ok(Self {
            decoder,
            finished: false,
        })
    }

    fn push(
        &mut self,
        mut input: &[u8],
        output: &mut JsonBodyBuffer,
        limit: usize,
    ) -> Result<(), RequestDecodeError> {
        let mut chunk = [0u8; 8192];
        loop {
            // 窗口限制跨帧有效，所有帧共用展开上限，超限探测只占一个栈上字节
            let budget = limit - output.len();
            let size = chunk.len().min(budget.saturating_add(1));
            let status = self
                .decoder
                .run_on_buffers(input, &mut chunk[..size])
                .map_err(|_| RequestDecodeError::MalformedJson)?;
            if status.bytes_written > budget {
                return Err(RequestDecodeError::DecompressedBodyTooLarge { limit_bytes: limit });
            }
            output.append(&chunk[..status.bytes_written], limit);
            input = &input[status.bytes_read..];
            self.finished = status.remaining == 0;
            if input.is_empty() && (self.finished || status.bytes_written < size) {
                return Ok(());
            }
            if status.bytes_read == 0 && status.bytes_written == 0 {
                return Err(RequestDecodeError::MalformedJson);
            }
        }
    }
}
