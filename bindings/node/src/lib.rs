use napi::bindgen_prelude::*;
use napi_derive::napi;

#[napi(object)]
pub struct Reply {
    pub handle: u32,
    pub data: Buffer,
}

#[napi]
pub async fn call(handle: u32, op: String, data: Buffer, option: String) -> Result<Reply> {
    let reply = openprox_bridge::call(handle, &op, &data, &option)
        .await
        .map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(Reply {
        handle: reply.handle,
        data: reply.data.into(),
    })
}

#[napi]
pub fn close(handle: u32) {
    openprox_bridge::close(handle);
}
