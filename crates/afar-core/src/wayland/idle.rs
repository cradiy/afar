use std::{
    collections::HashMap,
    io,
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

use rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, timerfd_create, timerfd_settime,
};
use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::ext::idle_notify::v1::server::{
            ext_idle_notification_v1 as notification, ext_idle_notifier_v1 as notifier,
        },
        wayland_server::{Client, DataInit, DisplayHandle, New, backend::ClientId},
    },
    wayland::{Dispatch2, GlobalDispatch2, idle_inhibit::IdleInhibitManagerState},
};

use super::{InputActivity, ObjectId, Resource, State, WaylandServer};

mod inhibit;
pub use inhibit::SceneVisibility;

const MAX_NOTIFICATIONS: usize = 512;
pub(super) const MAX_CLIENT_NOTIFICATIONS: usize = 128;

pub(super) struct Idle {
    pub timer: OwnedFd,
    notifications: HashMap<ObjectId, Notification>,
    activity: bool,
    armed: Option<Instant>,
    inhibitors: HashMap<ObjectId, usize>,
    visibility: HashMap<smithay::output::WeakOutput, SceneVisibility>,
    external_inhibited: bool,
    inhibited: bool,
    _inhibit: IdleInhibitManagerState,
}

struct Notification {
    resource: notification::ExtIdleNotificationV1,
    timeout: Duration,
    input_only: bool,
    deadline: Option<Instant>,
}

pub(super) struct Manager;
pub(super) struct NotificationData;

impl Idle {
    pub(super) fn new(display: &DisplayHandle) -> io::Result<Self> {
        let timer = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )?;
        display.create_global::<State, notifier::ExtIdleNotifierV1, _>(2, Manager);
        Ok(Self {
            timer,
            notifications: HashMap::new(),
            activity: false,
            armed: None,
            inhibitors: HashMap::new(),
            visibility: HashMap::new(),
            external_inhibited: false,
            inhibited: false,
            _inhibit: IdleInhibitManagerState::new::<State>(display),
        })
    }

    pub(super) fn activity(&mut self) {
        self.activity |= !self.notifications.is_empty();
    }

    fn set_inhibited(&mut self, inhibited: bool) {
        if self.inhibited == inhibited {
            return;
        }
        self.inhibited = inhibited;
        if !inhibited {
            let now = Instant::now();
            for notification in self.notifications.values_mut() {
                if !notification.input_only && notification.deadline.is_some() {
                    notification.deadline = Some(now + notification.timeout);
                }
            }
        }
    }

    pub(super) fn refresh(&mut self) -> io::Result<()> {
        if self.notifications.is_empty() && self.armed.is_none() {
            self.activity = false;
            return Ok(());
        }
        let now = Instant::now();
        if std::mem::take(&mut self.activity) {
            for notification in self.notifications.values_mut() {
                if notification.deadline.is_none() {
                    notification.resource.resumed();
                }
                notification.deadline = Some(now + notification.timeout);
            }
        }
        let mut next = None;
        for notification in self.notifications.values_mut() {
            if self.inhibited && !notification.input_only {
                continue;
            }
            if let Some(deadline) = notification.deadline {
                if deadline <= now {
                    notification.resource.idled();
                    notification.deadline = None;
                } else {
                    next = Some(next.map_or(deadline, |previous: Instant| previous.min(deadline)));
                }
            }
        }
        if self.armed != next {
            let delay = next.map_or(Duration::ZERO, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_nanos(1))
            });
            // Rearming retires the one-shot expiration as well as its readiness.
            timerfd_settime(
                &self.timer,
                TimerfdTimerFlags::empty(),
                &Itimerspec {
                    it_interval: Default::default(),
                    it_value: delay.try_into().unwrap(),
                },
            )
            .map_err(|error| io::Error::other(format!("cannot arm seat idle timer: {error}")))?;
            self.armed = next;
        }
        Ok(())
    }
}

impl WaylandServer {
    /// Count trusted physical activity consumed outside ordinary input routing,
    /// such as a backend VT shortcut. Virtual replay must not call this method.
    pub fn notify_seat_activity(&mut self) {
        self.state.notify_activity();
    }

    /// Apply or release external (for example, D-Bus portal) idle inhibition.
    /// Active inhibition suppresses non-input-only `ext_idle_notify_v1` timeouts
    /// while the session is active, and rearms timers when released.
    pub fn set_external_idle_inhibited(&mut self, inhibited: bool) {
        if self.state.idle.external_inhibited == inhibited {
            return;
        }
        self.state.idle.external_inhibited = inhibited;
        self.refresh_idle_inhibition();
        let _ = self.state.idle.refresh();
    }

    pub fn idle_inhibited(&self) -> bool {
        self.state.idle.inhibited
    }
}

impl State {
    pub(super) fn notify_activity(&mut self) {
        if self.input_activity == InputActivity::Enabled && self.virtual_pointers.current.is_none()
        {
            self.idle.activity();
        }
    }
}

impl GlobalDispatch2<notifier::ExtIdleNotifierV1, State> for Manager {
    fn bind(
        &self,
        _: &mut State,
        _: &DisplayHandle,
        _: &Client,
        resource: New<notifier::ExtIdleNotifierV1>,
        data: &mut DataInit<'_, State>,
    ) {
        data.init(resource, Manager);
    }
}
impl Dispatch2<notifier::ExtIdleNotifierV1, State> for Manager {
    fn request(
        &self,
        state: &mut State,
        client: &Client,
        _: &notifier::ExtIdleNotifierV1,
        request: notifier::Request,
        display: &DisplayHandle,
        data: &mut DataInit<'_, State>,
    ) {
        let (id, timeout, seat, input_only) = match request {
            notifier::Request::GetIdleNotification { id, timeout, seat } => {
                (id, timeout, seat, false)
            }
            notifier::Request::GetInputIdleNotification { id, timeout, seat } => {
                (id, timeout, seat, true)
            }
            notifier::Request::Destroy => return,
            _ => unreachable!(),
        };
        let resource = data.init(id, NotificationData);
        if Seat::<State>::from_resource(&seat).as_ref() != Some(&state.seat) {
            return;
        }
        let idle = &mut state.idle;
        if idle.notifications.len() >= MAX_NOTIFICATIONS
            || idle
                .notifications
                .keys()
                .filter(|id| id.same_client_as(&resource.id()))
                .count()
                >= MAX_CLIENT_NOTIFICATIONS
        {
            super::post_no_memory(
                display,
                client.id(),
                "seat idle notification capacity exceeded".into(),
            );
            return;
        }
        let timeout = Duration::from_millis(u64::from(timeout));
        idle.notifications.insert(
            resource.id(),
            Notification {
                resource,
                timeout,
                input_only,
                deadline: Some(Instant::now() + timeout),
            },
        );
    }
}
impl Dispatch2<notification::ExtIdleNotificationV1, State> for NotificationData {
    fn request(
        &self,
        _: &mut State,
        _: &Client,
        _: &notification::ExtIdleNotificationV1,
        request: notification::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            notification::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &notification::ExtIdleNotificationV1,
    ) {
        state.idle.notifications.remove(&resource.id());
    }
}
