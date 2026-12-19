use std::{env, io, path::PathBuf, time::Duration};

use async_channel::{Receiver, Sender};
use interprocess::local_socket::{
    GenericNamespaced, ListenerOptions, ToNsName,
    tokio::{Stream, prelude::*},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    runtime::Builder,
    time::timeout,
};

use super::{Activation, OPEN_FILE, ROOT_URI, Target, invalid_link, link_target, open_file_argument};
use crate::desktop::video::{MAX_PATH_BYTES, validate_path_syntax};

const MAX_TOKEN_BYTES: usize = 4096;
const MAX_FRAME_BYTES: usize = 6 * (MAX_PATH_BYTES + MAX_TOKEN_BYTES) + 128;
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPTED: u8 = 1;

pub enum Startup {
    Primary {
        activations: Receiver<Activation>,
        restore_session: bool,
    },
    Forwarded,
}

#[derive(Deserialize, Serialize)]
struct Handoff {
    target: HandoffTarget,
    #[cfg(target_os = "linux")]
    token: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
enum HandoffTarget {
    Raise,
    Link(String),
    LocalVideo(PathBuf),
}

impl TryFrom<Handoff> for Activation {
    type Error = io::Error;

    fn try_from(handoff: Handoff) -> io::Result<Self> {
        let target = match handoff.target {
            HandoffTarget::Raise => None,
            HandoffTarget::Link(uri) => Some(link_target(&uri).ok_or_else(invalid_link)?),
            HandoffTarget::LocalVideo(path) => {
                validate_path_syntax(&path)?;
                Some(Target::LocalVideo(path))
            }
        };
        Ok(Self {
            target,
            #[cfg(target_os = "linux")]
            token: handoff.token.filter(|token| valid_token(token)),
        })
    }
}

fn startup_target(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<HandoffTarget> {
    let Some(first) = args.next() else {
        return Ok(HandoffTarget::Raise);
    };
    if first == OPEN_FILE {
        return open_file_argument(args).map(HandoffTarget::LocalVideo);
    }
    let uri = first.into_string().map_err(|_| invalid_link())?;
    if args.next().is_some() {
        return Err(invalid_link());
    }
    #[cfg(target_os = "linux")]
    {
        if std::path::Path::new(&uri).is_absolute() {
            return Ok(HandoffTarget::LocalVideo(uri.into()));
        }
        if uri.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:")) {
            return super::file_url_path(&uri).map(HandoffTarget::LocalVideo);
        }
        if let Some((route, query)) = uri.split_once('?')
            && query.contains(' ')
        {
            return Ok(HandoffTarget::Link(format!("{route}?{}", query.replace(' ', "%20"))));
        }
    }
    if uri.is_empty() || uri.eq_ignore_ascii_case(ROOT_URI) {
        Ok(HandoffTarget::Raise)
    } else {
        Ok(HandoffTarget::Link(uri))
    }
}

#[cfg(target_os = "linux")]
fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && !token.bytes().any(|byte| byte.is_ascii_control())
}

pub fn start() -> io::Result<Startup> {
    let target = startup_target(env::args_os().skip(1))?;
    let activation = Activation::try_from(Handoff {
        target: target.clone(),
        #[cfg(target_os = "linux")]
        token: None,
    })?;
    let name = socket_name()?.to_ns_name::<GenericNamespaced>()?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let bind = || runtime.block_on(async { ListenerOptions::new().name(name.clone()).create_tokio() });
    let listener = match bind() {
        Ok(listener) => listener,
        Err(error) if address_in_use(&error) => {
            let handoff = Handoff {
                target,
                #[cfg(target_os = "linux")]
                token: env::var("XDG_ACTIVATION_TOKEN").ok().filter(|token| valid_token(token)),
            };
            match runtime
                .block_on(async { timeout(HANDOFF_TIMEOUT, forward(name.clone(), handoff)).await })?
            {
                Ok(()) => return Ok(Startup::Forwarded),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::NotFound
                    ) =>
                {
                    bind()?
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };

    let (sender, startup) = primary(activation)?;
    std::thread::Builder::new()
        .name("giligili-activation".into())
        .spawn(move || {
            runtime.block_on(async move {
                while let Ok(mut stream) = listener.accept().await {
                    let _ = timeout(HANDOFF_TIMEOUT, receive(&mut stream, &sender)).await;
                }
            });
        })?;
    Ok(startup)
}

fn primary(activation: Activation) -> io::Result<(Sender<Activation>, Startup)> {
    let (sender, activations) = async_channel::bounded(32);
    let restore_session = activation.target.is_none();
    if !restore_session {
        sender
            .try_send(activation)
            .map_err(|_| io::Error::other("无法初始化激活请求队列"))?;
    }
    Ok((sender, Startup::Primary { activations, restore_session }))
}

async fn forward(name: interprocess::local_socket::Name<'_>, handoff: Handoff) -> io::Result<()> {
    let mut stream = Stream::connect(name).await?;
    verify_peer(&stream)?;
    #[cfg(windows)]
    if let Some(pid) = stream.peer_creds()?.pid() {
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        unsafe { AllowSetForegroundWindow(pid) };
    }
    let mut frame = serde_json::to_vec(&handoff)?;
    frame.push(b'\n');
    stream.write_all(&frame).await?;
    match stream.read_u8().await? {
        ACCEPTED => Ok(()),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "主窗口拒绝了打开请求")),
    }
}

async fn receive(stream: &mut Stream, sender: &Sender<Activation>) -> io::Result<()> {
    verify_peer(stream)?;
    let mut frame = Vec::new();
    BufReader::new(&mut *stream)
        .take(MAX_FRAME_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .await?;
    let frame = frame
        .strip_suffix(b"\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "无效的打开请求"))?;
    let activation = Activation::try_from(serde_json::from_slice::<Handoff>(frame)?)?;
    sender.send(activation).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
    stream.write_u8(ACCEPTED).await
}

fn address_in_use(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AddrInUse
        || cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied
}

#[cfg(target_os = "linux")]
fn socket_name() -> io::Result<String> {
    use md5::{Digest, Md5};

    let uid = rustix::process::geteuid().as_raw();
    let runtime = env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
    let display = env::var_os("DISPLAY").unwrap_or_default();
    let mut session = Md5::new();
    session.update(runtime.as_encoded_bytes());
    session.update(b"\0");
    session.update(display.as_encoded_bytes());
    session.update(b"\0");
    session.update(env::var_os("WAYLAND_DISPLAY").unwrap_or_default().as_encoded_bytes());
    Ok(format!("giligili.{uid}.{:x}.links", session.finalize()))
}

#[cfg(target_os = "linux")]
fn verify_peer(stream: &Stream) -> io::Result<()> {
    let Stream::UdSocket(socket) = stream;
    if socket.inner().peer_cred()?.uid() == rustix::process::geteuid().as_raw() {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(windows)]
fn socket_name() -> io::Result<String> {
    let session = session_id(std::process::id())?;
    Ok(if crate::package::is_packaged()? {
        format!("giligili.{session}.package.links")
    } else {
        format!("giligili.{session}.links")
    })
}

#[cfg(windows)]
fn session_id(pid: u32) -> io::Result<u32> {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

    let mut session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

#[cfg(windows)]
fn verify_peer(stream: &Stream) -> io::Result<()> {
    let pid = stream.peer_creds()?.pid().ok_or(io::ErrorKind::PermissionDenied)?;
    if session_id(pid)? == session_id(std::process::id())? {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

#[cfg(target_os = "linux")]
const BILIBILI_DESKTOP_ID: &str = "giligili.desktop";
#[cfg(target_os = "linux")]
const BILIBILI_HANDLER: &str = "x-scheme-handler/bilibili";
#[cfg(target_os = "linux")]
const BILIBILI_ARGUMENTS: &str = "%u";

#[cfg(target_os = "linux")]
pub fn register_protocol() -> io::Result<()> {
    use gio_unix::{DesktopAppInfo, prelude::AppInfoExt};

    let _write = super::super::MIME_ASSOCIATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = super::super::write_desktop_entry(
        BILIBILI_DESKTOP_ID,
        BILIBILI_ARGUMENTS,
        &format!("{BILIBILI_HANDLER};"),
    )?;
    let app = DesktopAppInfo::from_filename(path)
        .ok_or_else(|| io::Error::other("系统无法读取 GiliGili 的桌面入口"))?;
    app.set_as_default_for_type(BILIBILI_HANDLER).map_err(io::Error::other)
}

#[cfg(target_os = "linux")]
pub(in crate::desktop) fn remove_appimage_entry(images: &[&std::path::Path]) -> io::Result<()> {
    super::super::entry::remove_appimage_entry(
        BILIBILI_DESKTOP_ID,
        BILIBILI_ARGUMENTS,
        &format!("{BILIBILI_HANDLER};"),
        images,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_launch_accepts_one_local_file_or_deep_link() {
        let parse = |args: &[&str]| {
            let target = startup_target(args.iter().map(std::ffi::OsString::from))?;
            Activation::try_from(Handoff { target, token: None })
        };
        for input in ["/tmp/片 #20%.mp4", "file:///tmp/%E7%89%87%20%2320%25.mp4"] {
            assert!(matches!(
                parse(&[input]).unwrap().target,
                Some(Target::LocalVideo(path)) if path == std::path::Path::new("/tmp/片 #20%.mp4")
            ));
        }
        assert!(matches!(
            parse(&["bilibili://space/42"]).unwrap().target,
            Some(Target::Link(_))
        ));
        for query in ["KDE Plasma", "KDE%20Plasma"] {
            let uri = format!("bilibili://search?keyword={query}");
            assert!(matches!(
                parse(&[&uri]).unwrap().target,
                Some(Target::Link(app_core::links::LinkTarget::Page(url))) if url.query() == Some("keyword=KDE%20Plasma")
            ));
        }
        assert!(parse(&["file://remote/tmp/a.mp4"]).is_err());
        assert!(parse(&["/tmp/a.mp4", "/tmp/b.mp4"]).is_err());
    }

    #[test]
    fn ordinary_launch_restores_the_session_and_later_raises_still_focus() {
        let raise = || {
            Activation::try_from(Handoff {
                target: HandoffTarget::Raise,
                #[cfg(target_os = "linux")]
                token: None,
            })
            .unwrap()
        };
        let (sender, startup) = primary(raise()).unwrap();
        let Startup::Primary { activations, restore_session } = startup else {
            unreachable!()
        };
        assert!(restore_session);
        assert!(activations.is_empty());
        sender.try_send(raise()).unwrap();
        assert!(activations.try_recv().unwrap().target.is_none());
    }

    #[test]
    fn explicit_file_takes_precedence_over_the_last_page() {
        let file = std::env::temp_dir().join("clip.mp4");
        let activation = Activation::try_from(Handoff {
            target: HandoffTarget::LocalVideo(file.clone()),
            #[cfg(target_os = "linux")]
            token: None,
        })
        .unwrap();
        let (_, startup) = primary(activation).unwrap();
        let Startup::Primary { activations, restore_session } = startup else {
            unreachable!()
        };
        assert!(!restore_session);
        assert!(
            matches!(activations.try_recv().unwrap().target, Some(Target::LocalVideo(path)) if path == file)
        );
    }
}
