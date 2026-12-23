//! Whether the system blurs what is behind a window that asks for it. GPUI only repeats what was asked.

/// The compositor offers blur, by the protocols GPUI uses. X11 has none.
#[cfg(target_os = "linux")]
pub fn available() -> bool {
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::{
        Capability, Event, ExtBackgroundEffectManagerV1 as Manager,
    };

    struct Blur(bool);
    impl Dispatch<WlRegistry, GlobalListContents> for Blur {
        fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<Manager, ()> for Blur {
        fn event(blur: &mut Self, _: &Manager, event: Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let Event::Capabilities { flags: WEnum::Value(flags) } = event { blur.0 = flags.contains(Capability::Blur) }
        }
    }

    let Ok(connection) = Connection::connect_to_env() else { return false };
    let Ok((globals, mut queue)) = registry_queue_init::<Blur>(&connection) else { return false };
    let mut blur = Blur(false);
    if globals.bind::<Manager, _, _>(&queue.handle(), 1..=1, ()).is_ok() {
        return queue.roundtrip(&mut blur).is_ok() && blur.0;
    }
    globals.contents().with_list(|all| all.iter().any(|g| g.interface == "org_kde_kwin_blur_manager"))
}

#[cfg(target_os = "macos")]
pub fn available() -> bool {
    !objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn available() -> bool {
    false
}
