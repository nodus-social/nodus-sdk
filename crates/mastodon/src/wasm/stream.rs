//! The streaming socket: the `wss://`/`ws://` URL and the frames it delivers.

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

use crate::api::Streaming;
use crate::model::StreamKind;
use crate::rest::RestInstance;
use crate::wasm::client::{ActiveStream, GlooTransport};
use crate::{Error, Result};

impl Streaming for RestInstance<GlooTransport> {
    type Error = Error;

    fn subscribe(&self, kind: StreamKind) -> impl Future<Output = Result<()>> {
        core::future::ready(self.open_stream(kind))
    }
}

impl RestInstance<GlooTransport> {
    /// Opens the streaming socket and registers it.
    ///
    /// Kept out of [`Streaming::subscribe`] so that method can stay a plain
    /// function: the browser opens a socket synchronously, and an `async fn`
    /// whose body never awaits trips `clippy::unused_async`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Transport`] when the socket URL cannot be built or the
    /// browser rejects it. The rejection text is deliberately not forwarded:
    /// the browser quotes the URL it refused, and that URL carries the token.
    fn open_stream(&self, kind: StreamKind) -> Result<()> {
        let url = self.stream_url(kind)?;
        // The error is deliberately discarded: the browser's own message quotes
        // the URL it rejected, and that URL carries the access token.
        let socket = WebSocket::new(url.as_str()).map_err(|_| {
            Error::Transport("/api/v1/streaming: the browser rejected the socket URL".to_owned())
        })?;
        socket.set_binary_type(BinaryType::Arraybuffer);
        let shared = self.transport().shared().clone();
        let for_sink = shared.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let Some(sink) = for_sink.0.borrow().sink.clone() else {
                return;
            };
            if let Some(text) = event.data().as_string() {
                let _ = sink.call1(&JsValue::NULL, &JsValue::from_str(&text));
            }
        });
        let for_open = shared.clone();
        let on_open = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
            if let Some(cb) = for_open.0.borrow().lifecycle.clone() {
                let _ = cb.call1(&JsValue::NULL, &JsValue::from_str("connected"));
            }
        });
        let for_close = shared.clone();
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |_: CloseEvent| {
            if let Some(cb) = for_close.0.borrow().lifecycle.clone() {
                let _ = cb.call1(&JsValue::NULL, &JsValue::from_str("disconnected"));
            }
        });
        let for_error = shared.clone();
        let on_error = Closure::<dyn FnMut(Event)>::new(move |_: Event| {
            if let Some(cb) = for_error.0.borrow().lifecycle.clone() {
                let _ = cb.call1(&JsValue::NULL, &JsValue::from_str("error"));
            }
        });
        let stream = ActiveStream {
            kind,
            socket,
            on_message,
            on_open,
            on_close,
            on_error,
        };
        stream
            .socket
            .set_onmessage(Some(stream.on_message.as_ref().unchecked_ref()));
        stream
            .socket
            .set_onopen(Some(stream.on_open.as_ref().unchecked_ref()));
        stream
            .socket
            .set_onclose(Some(stream.on_close.as_ref().unchecked_ref()));
        stream
            .socket
            .set_onerror(Some(stream.on_error.as_ref().unchecked_ref()));
        let pruned: Vec<ActiveStream> = {
            let mut state = shared.0.borrow_mut();
            let mut keep = Vec::with_capacity(state.streams.len() + 1);
            let mut drop_list = Vec::new();
            for existing in state.streams.drain(..) {
                let closed = existing.socket.ready_state() >= WebSocket::CLOSING;
                if closed || existing.kind == kind {
                    drop_list.push(existing);
                } else {
                    keep.push(existing);
                }
            }
            keep.push(stream);
            state.streams = keep;
            drop_list
        };
        drop(pruned);
        Ok(())
    }
}
