// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The `wlr-output-management-unstable-v1` backend.
//!
//! This is the protocol a display settings window is supposed to use.  The
//! compositor advertises a head per output and a mode per head, and a client
//! sends one configuration that either applies as a whole or is refused as a
//! whole.  LabWC, Sway, River and Wayfire all implement it; niri does not, and
//! has a backend of its own.
//!
//! The client owns a second connection, beside GTK's.  A configuration has to
//! name every head the compositor advertised — omitting one is a protocol
//! error — so the state here keeps the head and mode proxies from the read
//! pass and builds the next configuration from them.

use wayland_client::event_created_child;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_output::Transform as WlrTransform;
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_head_v1::{
    self, AdaptiveSyncState, ZwlrOutputHeadV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};

use super::{Backend, BackendError, Features, Kind, planned_screens};
use crate::model::{Layout, Mode, Output, Transform, Vrr};

/// The highest protocol version this client understands: version 4 added
/// adaptive sync, and a compositor is bound to the lower of the two.
const MAX_VERSION: u32 = 4;

pub struct Wlr {
    connection: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
    manager: ZwlrOutputManagerV1,
    version: u32,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    serial: u32,
    version: u32,
    result: Option<Result<(), String>>,
}

struct Head {
    proxy: ZwlrOutputHeadV1,
    name: String,
    description: String,
    make: String,
    model: String,
    serial_number: Option<String>,
    physical: Option<(i32, i32)>,
    enabled: bool,
    modes: Vec<HeadMode>,
    current: Option<ZwlrOutputModeV1>,
    position: (i32, i32),
    transform: Transform,
    scale: f64,
    vrr: Vrr,
}

struct HeadMode {
    proxy: ZwlrOutputModeV1,
    width: u32,
    height: u32,
    refresh_mhz: u32,
    preferred: bool,
}

impl Head {
    fn new(proxy: ZwlrOutputHeadV1) -> Self {
        Self {
            proxy,
            name: String::new(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial_number: None,
            physical: None,
            enabled: false,
            modes: Vec::new(),
            current: None,
            position: (0, 0),
            transform: Transform::Normal,
            scale: 1.0,
            vrr: Vrr::Off,
        }
    }

    fn mode(&self) -> Option<Mode> {
        self.current
            .as_ref()
            .and_then(|current| self.modes.iter().find(|mode| mode.proxy == *current))
            .map(HeadMode::as_mode)
            .or_else(|| {
                self.modes
                    .iter()
                    .find(|mode| mode.preferred)
                    .map(HeadMode::as_mode)
            })
    }

    fn as_output(&self, version: u32) -> Output {
        let mut modes: Vec<Mode> = self.modes.iter().map(HeadMode::as_mode).collect();

        modes.sort();
        modes.dedup();

        Output {
            connector: self.name.clone(),
            description: if self.description.is_empty() {
                format!("{} {}", self.make.trim(), self.model.trim())
                    .trim()
                    .to_owned()
            } else {
                self.description.clone()
            },
            make: self.make.clone(),
            model: self.model.clone(),
            serial: self.serial_number.clone(),
            physical_mm: self.physical,
            modes,
            current: self.mode(),
            enabled: self.enabled,
            position: self.position,
            scale: self
                .scale
                .clamp(crate::model::MIN_SCALE, crate::model::MAX_SCALE),
            transform: self.transform,
            vrr: self.vrr,
            vrr_supported: version >= 4,
        }
    }
}

impl HeadMode {
    fn as_mode(&self) -> Mode {
        Mode {
            width: self.width,
            height: self.height,
            refresh_mhz: self.refresh_mhz,
            preferred: self.preferred,
        }
    }
}

impl State {
    fn head_mut(&mut self, proxy: &ZwlrOutputHeadV1) -> Option<&mut Head> {
        self.heads.iter_mut().find(|head| head.proxy == *proxy)
    }

    fn mode_head_mut(&mut self, proxy: &ZwlrOutputModeV1) -> Option<&mut Head> {
        self.heads
            .iter_mut()
            .find(|head| head.modes.iter().any(|mode| mode.proxy == *proxy))
    }

    fn outputs(&self) -> Vec<Output> {
        let mut outputs: Vec<Output> = self
            .heads
            .iter()
            .filter(|head| !head.name.is_empty())
            .map(|head| head.as_output(self.version))
            .collect();

        outputs.sort_by(|left, right| left.connector.cmp(&right.connector));

        outputs
    }
}

impl Wlr {
    pub fn connect() -> Result<Self, BackendError> {
        let connection = Connection::connect_to_env().map_err(|error| {
            BackendError::Unavailable(format!("no Wayland display to connect to: {error}"))
        })?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(|error| {
            BackendError::Unavailable(format!("could not read the Wayland registry: {error}"))
        })?;
        let qh = queue.handle();
        let manager: ZwlrOutputManagerV1 =
            globals.bind(&qh, 1..=MAX_VERSION, ()).map_err(|error| {
                BackendError::Unavailable(format!(
                    "this compositor does not offer wlr-output-management: {error}"
                ))
            })?;
        let version = manager.version();
        let mut state = State {
            version,
            ..State::default()
        };

        queue.roundtrip(&mut state).map_err(|error| {
            BackendError::Failed(format!("could not read the outputs: {error}"))
        })?;

        Ok(Self {
            connection,
            queue,
            qh,
            state,
            manager,
            version,
        })
    }

    fn output_for(&self, head: &Head) -> Output {
        head.as_output(self.version)
    }
}

impl Backend for Wlr {
    fn kind(&self) -> Kind {
        Kind::Wlr
    }

    fn detail(&self) -> String {
        format!("wlr-output-management v{}", self.version)
    }

    fn features(&self) -> Features {
        Features {
            vrr: self.version >= 4,
            vrr_on_demand: false,
            primary: false,
        }
    }

    fn outputs(&mut self) -> Result<Vec<Output>, BackendError> {
        self.queue.roundtrip(&mut self.state).map_err(|error| {
            BackendError::Failed(format!("could not read the outputs: {error}"))
        })?;

        Ok(self.state.outputs())
    }

    fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
        // A serial is only valid for the configuration it described; reading
        // the outputs again is how this client knows it still has the newest.
        self.queue.roundtrip(&mut self.state).map_err(|error| {
            BackendError::Failed(format!("could not read the outputs: {error}"))
        })?;

        let outputs = self.state.outputs();

        planned_screens(layout, &outputs).map_err(BackendError::Failed)?;

        enum Plan {
            Enable {
                mode: ModeTarget,
                position: (i32, i32),
                scale: f64,
                transform: Transform,
                vrr: Vrr,
            },
            Disable,
        }

        /// A mode object only exists while the compositor advertises it.  A
        /// disabled head can lose its mode objects (Sway does); `set_custom_mode`
        /// is the protocol's way to give it a size without one.
        enum ModeTarget {
            Advertised(ZwlrOutputModeV1),
            Custom(Mode),
        }

        let mut plans: Vec<(ZwlrOutputHeadV1, Plan)> = Vec::with_capacity(self.state.heads.len());

        for head in &self.state.heads {
            if head.name.is_empty() {
                continue;
            }

            let output = self.output_for(head);
            let plan = match layout.get(&head.name) {
                Some(wanted) => {
                    let state = wanted.resolved(&output);

                    if state.enabled {
                        let Some(mode) = state.mode.as_ref() else {
                            return Err(BackendError::Failed(format!(
                                "{} has no mode to switch to; choose a resolution for it first",
                                head.name
                            )));
                        };
                        let mode = head
                            .modes
                            .iter()
                            .find(|candidate| {
                                candidate.width == mode.width
                                    && candidate.height == mode.height
                                    && candidate.refresh_mhz == mode.refresh_mhz
                            })
                            .map(|candidate| ModeTarget::Advertised(candidate.proxy.clone()))
                            .unwrap_or_else(|| ModeTarget::Custom(mode.clone()));

                        Plan::Enable {
                            mode,
                            position: state.position,
                            scale: state.scale,
                            transform: state.transform,
                            vrr: state.vrr,
                        }
                    } else {
                        Plan::Disable
                    }
                }
                // The protocol requires every head to be named.  A head the
                // layout does not mention is given exactly what it has now.
                None => {
                    if head.enabled {
                        let Some(current) = head.current.clone().or_else(|| {
                            head.modes
                                .iter()
                                .find(|mode| mode.preferred)
                                .map(|mode| mode.proxy.clone())
                        }) else {
                            return Err(BackendError::Failed(format!(
                                "{} is on but the compositor reported no mode for it",
                                head.name
                            )));
                        };

                        Plan::Enable {
                            mode: ModeTarget::Advertised(current),
                            position: head.position,
                            scale: head.scale,
                            transform: head.transform,
                            vrr: head.vrr,
                        }
                    } else {
                        Plan::Disable
                    }
                }
            };

            plans.push((head.proxy.clone(), plan));
        }

        if plans.is_empty() {
            return Err(BackendError::Failed(
                "the compositor reported no outputs".to_owned(),
            ));
        }

        self.state.result = None;

        let configuration = self
            .manager
            .create_configuration(self.state.serial, &self.qh, ());

        for (head, plan) in &plans {
            match plan {
                Plan::Disable => configuration.disable_head(head),
                Plan::Enable {
                    mode,
                    position,
                    scale,
                    transform,
                    vrr,
                } => {
                    let configuration_head = configuration.enable_head(head, &self.qh, ());

                    match mode {
                        ModeTarget::Advertised(mode) => configuration_head.set_mode(mode),
                        ModeTarget::Custom(mode) => configuration_head.set_custom_mode(
                            mode.width as i32,
                            mode.height as i32,
                            mode.refresh_mhz as i32,
                        ),
                    }

                    configuration_head.set_position(position.0, position.1);
                    configuration_head.set_scale(*scale);
                    configuration_head.set_transform(transform_to(*transform));

                    if self.version >= 4 {
                        configuration_head.set_adaptive_sync(adaptive_sync_to(*vrr));
                    }
                }
            }
        }

        configuration.apply();

        // The compositor answers with succeeded, failed or cancelled.  A
        // roundtrip is what carries the answer; a few are allowed for a
        // compositor that batches the state change behind its own frame clock.
        for _ in 0..16 {
            if self.state.result.is_some() {
                break;
            }

            self.queue.roundtrip(&mut self.state).map_err(|error| {
                BackendError::Failed(format!("the compositor did not answer: {error}"))
            })?;
        }

        let result = self.state.result.take().unwrap_or_else(|| {
            Err("the compositor accepted the request but did not confirm it".to_owned())
        });

        // The protocol asks the client to destroy the configuration once the
        // answer has arrived; the head configurations go with it.
        configuration.destroy();

        match result {
            Ok(()) => {
                // Reflect what the compositor actually did, not what was asked:
                // a compositor may round a scale it does not support.
                self.queue.roundtrip(&mut self.state).map_err(|error| {
                    BackendError::Failed(format!("could not read the new layout: {error}"))
                })?;

                Ok(())
            }
            Err(message) => Err(BackendError::Failed(message)),
        }
    }
}

/// Keep the connection alive for as long as the backend; the display proxy is
/// what the protocol's objects belong to.
impl Drop for Wlr {
    fn drop(&mut self) {
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _state: &mut Self,
        _registry: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => state.heads.push(Head::new(head)),
            zwlr_output_manager_v1::Event::Done { serial } => state.serial = serial,
            zwlr_output_manager_v1::Event::Finished => state.heads.clear(),
            _ => {}
        }
    }

    // Head events create the zwlr_output_head_v1 proxies.  wayland-rs needs
    // the user data for those proxies before it can deliver the event; the
    // generated default panics, which is how a missing specialization turns
    // into a protocol client that dies on its first real compositor.
    event_created_child!(State, ZwlrOutputManagerV1, [
        0 => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn event(
        world: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let mut finished = false;

        if let Some(head) = world.head_mut(proxy) {
            match event {
                zwlr_output_head_v1::Event::Name { name } => head.name = name,
                zwlr_output_head_v1::Event::Description { description } => {
                    head.description = description;
                }
                zwlr_output_head_v1::Event::Make { make } => head.make = make,
                zwlr_output_head_v1::Event::Model { model } => head.model = model,
                zwlr_output_head_v1::Event::SerialNumber { serial_number } => {
                    head.serial_number = Some(serial_number);
                }
                zwlr_output_head_v1::Event::PhysicalSize { width, height } => {
                    if width > 0 && height > 0 {
                        head.physical = Some((width, height));
                    }
                }
                zwlr_output_head_v1::Event::Mode { mode } => {
                    head.modes.push(HeadMode {
                        proxy: mode,
                        width: 0,
                        height: 0,
                        refresh_mhz: 0,
                        preferred: false,
                    });
                }
                zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
                zwlr_output_head_v1::Event::CurrentMode { mode } => head.current = Some(mode),
                zwlr_output_head_v1::Event::Position { x, y } => head.position = (x, y),
                zwlr_output_head_v1::Event::Transform { transform } => {
                    head.transform = transform_from(transform);
                }
                zwlr_output_head_v1::Event::Scale { scale } => head.scale = scale,
                zwlr_output_head_v1::Event::AdaptiveSync { state } => {
                    head.vrr = match state {
                        WEnum::Value(AdaptiveSyncState::Enabled) => Vrr::On,
                        _ => Vrr::Off,
                    };
                }
                zwlr_output_head_v1::Event::Finished => finished = true,
                _ => {}
            }
        }

        if finished {
            world.heads.retain(|head| head.proxy != *proxy);
        }
    }

    // The head's Mode event (opcode 3) creates a zwlr_output_mode_v1 proxy.
    event_created_child!(State, ZwlrOutputHeadV1, [
        3 => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for State {
    fn event(
        world: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let mut finished = false;

        if let Some(head) = world.mode_head_mut(proxy) {
            match event {
                zwlr_output_mode_v1::Event::Size { width, height } => {
                    if let Some(mode) = head.modes.iter_mut().find(|mode| mode.proxy == *proxy) {
                        mode.width = width.max(0) as u32;
                        mode.height = height.max(0) as u32;
                    }
                }
                zwlr_output_mode_v1::Event::Refresh { refresh } => {
                    if let Some(mode) = head.modes.iter_mut().find(|mode| mode.proxy == *proxy) {
                        mode.refresh_mhz = refresh.max(0) as u32;
                    }
                }
                zwlr_output_mode_v1::Event::Preferred => {
                    if let Some(mode) = head.modes.iter_mut().find(|mode| mode.proxy == *proxy) {
                        mode.preferred = true;
                    }
                }
                zwlr_output_mode_v1::Event::Finished => finished = true,
                _ => {}
            }
        }

        if finished {
            for head in &mut world.heads {
                head.modes.retain(|mode| mode.proxy != *proxy);
            }
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_configuration_v1::Event::Succeeded => {
                state.result = Some(Ok(()));
            }
            zwlr_output_configuration_v1::Event::Failed => {
                state.result = Some(Err(
                    "the compositor refused the arrangement as a whole".to_owned()
                ));
            }
            zwlr_output_configuration_v1::Event::Cancelled => {
                state.result = Some(Err(
                    "the displays changed while the arrangement was being applied; try again"
                        .to_owned(),
                ));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrOutputConfigurationHeadV1,
        _event: <ZwlrOutputConfigurationHeadV1 as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

/// `wl_output.transform` numbers its eight transforms; the protocol carries
/// them as an enum, which wayland-rs hands over as a value or an unknown
/// number.  Both are read by number, so a future compositor's transform does
/// not need a match arm here.
fn transform_from(transform: WEnum<WlrTransform>) -> Transform {
    match transform {
        WEnum::Value(value) => transform_from_raw(value as u32),
        WEnum::Unknown(raw) => transform_from_raw(raw),
    }
}

fn transform_from_raw(raw: u32) -> Transform {
    match raw {
        1 => Transform::Rotate90,
        2 => Transform::Rotate180,
        3 => Transform::Rotate270,
        4 => Transform::Flipped,
        5 => Transform::Flipped90,
        6 => Transform::Flipped180,
        7 => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

fn transform_to(transform: Transform) -> WlrTransform {
    let raw = match transform {
        Transform::Normal => 0,
        Transform::Rotate90 => 1,
        Transform::Rotate180 => 2,
        Transform::Rotate270 => 3,
        Transform::Flipped => 4,
        Transform::Flipped90 => 5,
        Transform::Flipped180 => 6,
        Transform::Flipped270 => 7,
    };

    WlrTransform::try_from(raw).unwrap_or(WlrTransform::Normal)
}

fn adaptive_sync_to(vrr: Vrr) -> AdaptiveSyncState {
    match vrr {
        Vrr::Off => AdaptiveSyncState::Disabled,
        Vrr::On | Vrr::OnDemand => AdaptiveSyncState::Enabled,
    }
}
