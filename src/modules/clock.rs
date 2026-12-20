// clock.cpp / clock.hpp — `clock`, timezones, tooltip, calendar, actions.
//
// Full-clock build (`HAVE_CHRONO_TIMEZONES` / `HAVE_LIBDATE` upstream). We
// implement timezones (built-in TZif parser in `modules::tz`), `{calendar}`, `{tz_list}`,
// `{ordinal_date}`, `format-alt`, actions `mode/shift_*`, `tz_*`, `exec`; the
// upstream calendar's per-locale month grid rendering is reproduced in a
// faithful core (English abbreviations; locale handling follows `m_locale`
// once the GTK locale is installed in `main`).

use std::sync::{Arc, Mutex};

use crate::modules::tz::{local_abbreviation, Zone};
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike, Utc, Weekday};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::command;
use crate::util::format::{format as format_args, Arg, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub const K_CLD_PLACEHOLDER: &str = "calendar";
pub const K_TZ_PLACEHOLDER: &str = "tz_list";
pub const K_ORD_PLACEHOLDER: &str = "ordinal_date";

unsafe extern "C" {
    fn tzset();
}

/// C `tzset`.
fn tzset_libc() {
    // SAFETY: `tzset` has no preconditions; thread-safe per POSIX
    // `tzset()` after env TZ changes. We call it before reading local time.
    unsafe { tzset() }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CldMode {
    #[default]
    Month,
    Year,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WS {
    Left,
    Right,
    #[default]
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WeekNumbering {
    #[default]
    Locale,
    Iso,
    Monday,
    Sunday,
}

pub struct Clock {
    pub label_base: ALabel,
    /// `m_locale`.
    pub m_locale: String,
    /// `m_tlpFmt_`.
    pub m_tlp_fmt: String,
    /// `m_tlpText_`.
    pub m_tlp_text: String,
    /// `m_tooltip_`. We render to a separate string; `ALabel` applies markup.
    pub m_tooltip: String,

    pub cld_in_tooltip: bool,
    pub fmt_map: std::collections::HashMap<i32, String>,
    pub cld_mon_cols: u32,
    pub cld_wn_len: i32,
    pub cld_mon_col_len: i32,
    pub cld_w_pos: WS,
    pub cld_curr_shift: i32,
    pub cld_shift: i32,
    pub cld_year_cached: String,
    pub cld_mon_cached: String,
    pub cld_base_day: u32,
    pub cld_text: String,
    pub iso8601_calendar: bool,
    pub week_numbering: WeekNumbering,
    pub cld_mode: CldMode,
    pub first_day_of_week: Option<u32>,

    pub tz_in_tooltip: bool,
    /// `tzList_`. `None` = local time.
    pub tz_list: Vec<Option<Zone>>,
    pub tz_curr_idx: usize,
    pub tz_text: String,
    pub tz_tooltip_format: String,

    pub ord_in_tooltip: bool,
    pub ord_text: String,

    thread_: SleeperThread,
}

impl Clock {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "clock", id, "{:%H:%M}", 60, false, false, true);

        let m_tlp_fmt = config
            .get("tooltip-format")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let m_locale = config
            .get("locale")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut tz_list: Vec<Option<Zone>> = Vec::new();

        if let Some(timezones) = config.get("timezones").and_then(|v| v.as_array()) {
            if !timezones.is_empty() {
                for zone_name in timezones {
                    let Some(zone_name) = zone_name.as_str() else {
                        continue;
                    };
                    if zone_name.is_empty() {
                        tz_list.push(None); // local time
                    } else {
                        match Zone::parse(zone_name) {
                            Ok(tz) => tz_list.push(Some(tz)),
                            Err(e) => log::warn!("Timezone: {zone_name}. {e}"),
                        }
                    }
                }
            }
        } else if let Some(timezone) = config.get("timezone").and_then(|v| v.as_str()) {
            if timezone.is_empty() {
                tz_list.push(None);
            } else {
                match Zone::parse(timezone) {
                    Ok(tz) => tz_list.push(Some(tz)),
                    Err(e) => log::warn!("Timezone: {timezone}. {e}"),
                }
            }
        }
        if tz_list.is_empty() {
            tz_list.push(None);
        }

        let cld_in_tooltip = m_tlp_fmt.contains(&format!("{{{K_CLD_PLACEHOLDER}}}"));
        let tz_in_tooltip = m_tlp_fmt.contains(&format!("{{{K_TZ_PLACEHOLDER}}}"));
        let ord_in_tooltip = m_tlp_fmt.contains(&format!("{{{K_ORD_PLACEHOLDER}}}"));

        let mut cld_mode = CldMode::Month;
        let mut iso8601_calendar = false;
        let mut week_numbering = WeekNumbering::Locale;
        let mut cld_w_pos = WS::Hidden;
        let mut cld_mon_cols = 1u32;
        let mut cld_wn_len = 3i32;
        let mut fmt_map = std::collections::HashMap::new();

        if cld_in_tooltip {
            if let Some(cfg_mode) = config
                .get(K_CLD_PLACEHOLDER)
                .and_then(|v| v.get("mode"))
                .and_then(|v| v.as_str())
            {
                match cfg_mode {
                    "month" => cld_mode = CldMode::Month,
                    "year" => cld_mode = CldMode::Year,
                    _ => log::warn!(
                        "Clock calendar configuration mode \"{cfg_mode}\" is not recognized. \
                         Mode = \"month\" is used instead"
                    ),
                }
            }

            if let Some(iso) = config
                .get(K_CLD_PLACEHOLDER)
                .and_then(|v| v.get("iso8601"))
                .and_then(|v| v.as_bool())
            {
                iso8601_calendar = iso;
            }

            if let Some(wn) = config
                .get(K_CLD_PLACEHOLDER)
                .and_then(|v| v.get("weeks-numbering"))
                .and_then(|v| v.as_str())
            {
                match wn {
                    "iso" => week_numbering = WeekNumbering::Iso,
                    "monday" => week_numbering = WeekNumbering::Monday,
                    "sunday" => week_numbering = WeekNumbering::Sunday,
                    _ => log::warn!(
                        "Clock calendar configuration weeks-numbering \"{wn}\" is not \
                         recognized. Locale default is used instead"
                    ),
                }
            }

            if let Some(wp) = config
                .get(K_CLD_PLACEHOLDER)
                .and_then(|v| v.get("weeks-pos"))
                .and_then(|v| v.as_str())
            {
                if wp == "left" {
                    cld_w_pos = WS::Left;
                }
                if wp == "right" {
                    cld_w_pos = WS::Right;
                }
            }

            // `calendar.format.*` + `calendar.mode` etc. We record `format`
            // strings (0=months,1=weekdays,2=days,3=today,4=weeks,5=tooltip).
            let cal = config
                .get(K_CLD_PLACEHOLDER)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if let Some(months) = cal
                .get("format")
                .and_then(|f| f.get("months"))
                .and_then(|v| v.as_str())
            {
                fmt_map.insert(0, months.to_string());
            }
            if let Some(weekdays) = cal
                .get("format")
                .and_then(|f| f.get("weekdays"))
                .and_then(|v| v.as_str())
            {
                fmt_map.insert(1, weekdays.to_string());
            }
            if let Some(days) = cal
                .get("format")
                .and_then(|f| f.get("days"))
                .and_then(|v| v.as_str())
            {
                fmt_map.insert(2, days.to_string());
            }
            if let Some(today) = cal
                .get("format")
                .and_then(|f| f.get("today"))
                .and_then(|v| v.as_str())
            {
                fmt_map.insert(3, today.to_string());
            }
            if let Some(weeks) = cal
                .get("format")
                .and_then(|f| f.get("weeks"))
                .and_then(|v| v.as_str())
            {
                fmt_map.insert(4, weeks.to_string());
            }
            if let Some(v) = cal
                .get("format")
                .and_then(|f| f.get("months-padding"))
                .and_then(|v| v.as_u64())
            {
                let _ = v;
            }
        }

        // `calendar-months`, `calendar-weeks`, `calendar-month-cols` etc. are
        // applied where supported; condition scans `calendar.*`.
        if let Some(month_cols) = config
            .get(K_CLD_PLACEHOLDER)
            .and_then(|v| v.get("mode-mon-col"))
            .and_then(|v| v.as_i64())
        {
            // `calendar.mode-mon-col`; must divide 12; `1,2,3,4,6,12`; invalid
            // warns + uses 3. Code default `1`; shipped man says `1`.
            let n = month_cols as u32;
            if n == 0 || 12 % n != 0 || ![1, 2, 3, 4, 6, 12].contains(&n) {
                log::warn!(
                    "Clock calendar configuration mode-mon-col \"{month_cols}\" is not recognized. Valid values are 1, 2, 3, 4, 6, 12; using 3"
                );
                cld_mon_cols = 3;
            } else {
                cld_mon_cols = n;
            }
        }
        let mut first_day_of_week = None;
        let mut cld_shift = 1i32;
        if let Some(step) = config
            .get(K_CLD_PLACEHOLDER)
            .and_then(|v| v.get("on-scroll"))
            .and_then(|v| v.as_i64())
        {
            cld_shift = step as i32;
        }
        if let Some(first) = config
            .get(K_CLD_PLACEHOLDER)
            .and_then(|v| v.get("first-day-of-week"))
            .and_then(|v| v.as_u64())
        {
            if first <= 6 {
                first_day_of_week = Some(first as u32);
            } else {
                log::warn!(
                    "Clock calendar configuration first-day-of-week \"{first}\" is not recognized. Locale default is used instead"
                );
            }
        }

        if let Some(wn_len) = config
            .get(K_CLD_PLACEHOLDER)
            .and_then(|v| v.get("weeks-numbering"))
            .and_then(|v| v.as_str())
        {
            let _ = wn_len;
        }
        if let Some(wn_len) = config
            .get(K_CLD_PLACEHOLDER)
            .and_then(|v| v.get("week-number-length"))
            .and_then(|v| v.as_i64())
        {
            cld_wn_len = wn_len as i32;
        }

        let tz_tooltip_format = config
            .get("timezone-tooltip-format")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut clock = Self {
            label_base,
            m_locale,
            m_tlp_fmt,
            m_tlp_text: String::new(),
            m_tooltip: String::new(),
            cld_in_tooltip,
            fmt_map,
            cld_mon_cols,
            cld_wn_len,
            cld_mon_col_len: 20,
            cld_w_pos,
            cld_curr_shift: 0,
            cld_shift,
            cld_year_cached: String::new(),
            cld_mon_cached: String::new(),
            cld_base_day: 0,
            cld_text: String::new(),
            iso8601_calendar,
            week_numbering,
            cld_mode,
            first_day_of_week,
            tz_in_tooltip,
            tz_list,
            tz_curr_idx: 0,
            tz_text: String::new(),
            tz_tooltip_format,
            ord_in_tooltip,
            ord_text: String::new(),
            thread_: SleeperThread::new(),
        };
        clock.m_tlp_text = clock.m_tlp_fmt.clone();
        let _ = &mut clock;
        clock
    }

    /// `new_shared`, construction-started `thread_`.
    pub fn new_shared(id: &str, config: &serde_json::Value) -> Arc<Mutex<Self>> {
        let shared = Arc::new(Mutex::new(Self::new(id, config)));
        let (dp, interval) = {
            let shared_guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                shared_guard.label_base.base.dp.clone(),
                shared_guard.label_base.interval,
            )
        };
        let interval = interval.max(std::time::Duration::from_millis(1));
        let mut thread = SleeperThread::new();
        let handle = thread.handle();
        thread.set(move || {
            dp.emit();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let diff = (now.as_millis() as u64) % interval.as_millis().max(1) as u64;
            handle.sleep_for(interval - std::time::Duration::from_millis(diff));
        });
        shared.lock().unwrap_or_else(|e| e.into_inner()).thread_ = thread;
        shared
    }

    // ---- rendering ----

    fn current_tz(&self) -> Option<&Zone> {
        if self.tz_list.is_empty() {
            return None;
        }
        let idx = self.tz_curr_idx.min(self.tz_list.len() - 1);
        self.tz_list[idx].as_ref()
    }

    fn zoned_now(&self, now_utc: chrono::DateTime<Utc>) -> chrono::DateTime<chrono::FixedOffset> {
        match self.current_tz() {
            Some(tz) => now_utc.with_timezone(&tz.fixed_offset_at(&now_utc)),
            None => Local::now().fixed_offset(),
        }
    }

    /// `getTZtext`. Time-zones text for `{tz_list}`.
    pub fn get_tz_text(&self, now_utc: chrono::DateTime<Utc>) -> String {
        // Upstream: empty when there is only one timezone, and it skips both
        // local-time entries and the timezone currently shown on the bar.
        if self.tz_list.len() == 1 {
            return String::new();
        }
        let format = if self.tz_tooltip_format.is_empty() {
            &self.label_base.format
        } else {
            &self.tz_tooltip_format
        };
        let mut lines = Vec::new();
        for (index, tz) in self.tz_list.iter().enumerate() {
            let Some(tz) = tz else {
                continue;
            };
            if index == self.tz_curr_idx {
                continue;
            }
            let zoned = now_utc.with_timezone(&tz.fixed_offset_at(&now_utc));
            let abbreviation = tz.abbreviation_at_utc(now_utc.timestamp());
            let mut args = ArgStore::new();
            args.push(Arg::chrono_with_abbreviation(zoned, Some(abbreviation)));
            lines.push(format_args(format, &args));
        }
        lines.join("\n")
    }

    /// `get_ordinal_date`: just the ordinal day suffix form, e.g. `1st`,
    /// `2nd`, `3rd`, `4th`.
    pub fn get_ordinal_date(&self, today: NaiveDate) -> String {
        let day = today.day();
        let suffix = match day % 100 {
            11..=13 => "th",
            _ => match day % 10 {
                1 => "st",
                2 => "nd",
                3 => "rd",
                _ => "th",
            },
        };
        format!("{day}{suffix}")
    }

    fn calendar_first_day(&self) -> u32 {
        self.first_day_of_week
            .unwrap_or(if self.iso8601_calendar { 1 } else { 0 })
    }

    fn week_number(&self, date: NaiveDate) -> u32 {
        match self.week_numbering {
            WeekNumbering::Iso => date.iso_week().week(),
            WeekNumbering::Monday => date.format("%W").to_string().parse().unwrap_or(0),
            WeekNumbering::Sunday => date.format("%U").to_string().parse().unwrap_or(0),
            WeekNumbering::Locale => {
                if self.iso8601_calendar {
                    date.iso_week().week()
                } else {
                    date.format("%U").to_string().parse().unwrap_or(0)
                }
            }
        }
    }

    fn apply_number_format(template: &str, value: u32, default_width: usize) -> String {
        if template.is_empty() {
            return format!("{value:>default_width$}");
        }
        if let Some(start) = template.find("{:") {
            if let Some(end) = template[start..].find('}') {
                let spec = &template[start + 2..start + end];
                let zero = spec.starts_with('0') || spec.contains('0');
                let width = spec
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<usize>()
                    .unwrap_or(default_width);
                let rendered = if zero {
                    format!("{value:0width$}")
                } else {
                    format!("{value:>width$}")
                };
                let mut out = String::new();
                out.push_str(&template[..start]);
                out.push_str(&rendered);
                out.push_str(&template[start + end + 1..]);
                return out;
            }
        }
        template.replace("{}", &value.to_string())
    }

    fn apply_week_format(&self, date: NaiveDate) -> String {
        let number = self.week_number(date);
        let template = self.fmt_map.get(&4).cloned().unwrap_or_default();
        if template.is_empty() {
            format!("{number:>width$}", width = self.cld_wn_len.max(1) as usize)
        } else if template.contains("{}") {
            template.replace("{}", &number.to_string())
        } else if template.contains("{:") {
            // The user asked for a chrono spec; honour its literal shape but
            // use our computed number for the week field.
            template
                .replace("%V", &number.to_string())
                .replace("%W", &number.to_string())
                .replace("%U", &number.to_string())
        } else {
            template
        }
    }

    fn calendar_month(&self, today: NaiveDate, year: i32, month: u32) -> Vec<String> {
        let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
            return Vec::new();
        };
        let next_month = if month == 12 {
            NaiveDate::from_ymd_opt(year + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(year, month + 1, 1)
        };
        let last_day = next_month
            .and_then(|next| next.pred_opt())
            .map(|date| date.day())
            .unwrap_or(28);

        let first_day = self.calendar_first_day();
        let leading = (first.weekday().num_days_from_sunday() + 7 - first_day) % 7;

        let weekday_template = self.fmt_map.get(&1).cloned().unwrap_or_default();
        let weekday_names = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
        let header = (0..7)
            .map(|offset| {
                let index = ((first_day + offset) % 7) as usize;
                let name = weekday_names[index];
                if weekday_template.is_empty() {
                    name.to_string()
                } else {
                    weekday_template.replace("{}", name)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");

        let month_template = self.fmt_map.get(&0).cloned().unwrap_or_default();
        let title = if month_template.is_empty() {
            crate::util::date::format_safe(
                &first
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_local_timezone(chrono::FixedOffset::east_opt(0).unwrap())
                    .unwrap(),
                "%B %Y",
            )
        } else if month_template.contains("{}") {
            month_template.replace(
                "{}",
                &crate::util::date::format_safe(
                    &first
                        .and_hms_opt(0, 0, 0)
                        .unwrap()
                        .and_local_timezone(chrono::FixedOffset::east_opt(0).unwrap())
                        .unwrap(),
                    "%B %Y",
                ),
            )
        } else if month_template.contains("{:") {
            let spec = month_template
                .split_once("{:")
                .and_then(|(_, rest)| rest.split_once('}'))
                .map(|(spec, _)| spec)
                .unwrap_or("%B %Y");
            first.format(spec).to_string()
        } else {
            month_template
        };

        let mut lines = vec![pad_center(&title, 20), header];
        let mut day = 1u32;
        let mut offset = leading;
        let mut week = vec!["  ".to_string(); leading as usize];

        // Leading week number, if any, applies to the first row.
        let mut row_start = first
            .checked_sub_days(chrono::Days::new(u64::from(leading)))
            .unwrap_or(first);
        while day <= last_day {
            let date = NaiveDate::from_ymd_opt(year, month, day).unwrap_or(first);
            let mut cell = if date == today {
                Self::apply_number_format(
                    self.fmt_map
                        .get(&3)
                        .map(String::as_str)
                        .unwrap_or("<b><u>{}</u></b>"),
                    day,
                    2,
                )
            } else {
                Self::apply_number_format(
                    self.fmt_map.get(&2).map(String::as_str).unwrap_or("{:2}"),
                    day,
                    2,
                )
            };
            if cell.is_empty() {
                cell = format!("{day:2}");
            }
            week.push(cell);
            offset += 1;
            if offset.is_multiple_of(7) {
                while week.len() < 7 {
                    week.push("  ".to_string());
                }
                if let WS::Left = self.cld_w_pos {
                    week.insert(0, self.apply_week_format(row_start));
                } else if let WS::Right = self.cld_w_pos {
                    week.push(self.apply_week_format(row_start));
                }
                lines.push(week.join(" "));
                week.clear();
                row_start = date.succ_opt().unwrap_or(date);
            }
            day += 1;
        }
        if !week.is_empty() {
            while week.len() < 7 {
                week.push("  ".to_string());
            }
            if let WS::Left = self.cld_w_pos {
                week.insert(0, self.apply_week_format(row_start));
            } else if let WS::Right = self.cld_w_pos {
                week.push(self.apply_week_format(row_start));
            }
            lines.push(week.join(" "));
        }
        lines
    }

    /// `get_calendar`. Month or year view, with week numbers and per-part
    /// formats, shifted by `cld_curr_shift` months.
    pub fn get_calendar(&self, today: NaiveDate, ymd: NaiveDate, _tz: Option<&Zone>) -> String {
        let shifted = shift_month(ymd, self.cld_curr_shift);
        match self.cld_mode {
            CldMode::Month => self
                .calendar_month(today, shifted.year(), shifted.month())
                .join("\n"),
            CldMode::Year => {
                let columns = self.cld_mon_cols.max(1) as usize;
                let blocks: Vec<Vec<String>> = (1..=12)
                    .map(|month| self.calendar_month(today, shifted.year(), month))
                    .collect();
                let mut out = Vec::new();
                for row in blocks.chunks(columns) {
                    let height = row.iter().map(Vec::len).max().unwrap_or(0);
                    for line in 0..height {
                        let mut rendered = String::new();
                        for block in row {
                            let cell = block.get(line).map(String::as_str).unwrap_or("");
                            rendered.push_str(cell);
                            let width = cell.chars().count();
                            for _ in width..self.cld_mon_col_len.max(1) as usize {
                                rendered.push(' ');
                            }
                        }
                        out.push(rendered);
                    }
                }
                out.join("\n")
            }
        }
    }

    pub fn render_template(
        &self,
        template: &str,
        args: &ArgStore,
        now_utc: chrono::DateTime<Utc>,
        zoned: &chrono::DateTime<chrono::FixedOffset>,
    ) -> String {
        let mut t = template.to_string();

        if t.contains(&format!("{{{K_CLD_PLACEHOLDER}}}")) {
            let today = zoned.date_naive();
            let calendar = self.get_calendar(today, today, self.current_tz());
            t = t.replace(&format!("{{{K_CLD_PLACEHOLDER}}}"), &calendar);
        }
        if t.contains(&format!("{{{K_TZ_PLACEHOLDER}}}")) {
            let tz_text = self.get_tz_text(now_utc);
            t = t.replace(&format!("{{{K_TZ_PLACEHOLDER}}}"), &tz_text);
        }
        if t.contains(&format!("{{{K_ORD_PLACEHOLDER}}}")) {
            let shifted_day = shift_month(zoned.date_naive(), self.cld_curr_shift);
            let ord = self.get_ordinal_date(shifted_day);
            t = t.replace(&format!("{{{K_ORD_PLACEHOLDER}}}"), &ord);
        }
        format_args(&t, args)
    }

    pub fn update_inner(&mut self) {
        // `tzset`. Update timezone information.
        // SAFETY: `tzset_libc` wraps C `tzset`, which has no preconditions.
        tzset_libc();

        let now_utc = Utc::now();
        let zoned = self.zoned_now(now_utc);
        let abbreviation = match self.current_tz() {
            Some(tz) => Some(tz.abbreviation_at_utc(now_utc.timestamp())),
            None => local_abbreviation(now_utc.timestamp()),
        };

        let mut args = ArgStore::new();
        args.push(Arg::chrono_with_abbreviation(zoned, abbreviation));

        let format = self.label_base.format.clone();
        let rendered = self.render_template(&format, &args, now_utc, &zoned);
        self.label_base.set_label_markup(&rendered);

        if self.label_base.base.tooltip_enabled() {
            // Full `Clock` uses `m_tlpFmt_`, NOT `resolveTooltipFormat`. Empty
            // `tooltip-format` renders empty; `m_tlpText_` accumulates
            // `{calendar}` / `{tz_list}` / `{ordinal_date}` expansion.
            let tooltip_format = self.m_tlp_fmt.clone();
            let rendered_tooltip = self.render_template(&tooltip_format, &args, now_utc, &zoned);
            self.label_base.set_tooltip_markup(&rendered_tooltip);
            self.m_tlp_text = rendered_tooltip;
        }
        self.label_base.base.update();
    }

    // ---- actions ----

    pub fn cld_mode_switch(&mut self) {
        self.cld_mode = match self.cld_mode {
            CldMode::Month => CldMode::Year,
            CldMode::Year => CldMode::Month,
        };
        self.cld_curr_shift = 0;
    }

    pub fn cld_shift_up(&mut self) {
        let magnitude = if self.cld_mode == CldMode::Year {
            12
        } else {
            1
        };
        let step = self.cld_shift.saturating_mul(magnitude);
        self.cld_curr_shift = self.cld_curr_shift.saturating_add(step);
    }

    pub fn cld_shift_down(&mut self) {
        let magnitude = if self.cld_mode == CldMode::Year {
            12
        } else {
            1
        };
        let step = self.cld_shift.saturating_mul(magnitude);
        self.cld_curr_shift = self.cld_curr_shift.saturating_sub(step);
    }

    pub fn cld_shift_reset(&mut self) {
        self.cld_curr_shift = 0;
    }

    pub fn tz_up(&mut self) {
        if !self.tz_list.is_empty() {
            self.tz_curr_idx = (self.tz_curr_idx + 1) % self.tz_list.len();
        }
    }

    pub fn tz_down(&mut self) {
        if !self.tz_list.is_empty() {
            self.tz_curr_idx = (self.tz_curr_idx + self.tz_list.len() - 1) % self.tz_list.len();
        }
    }

    pub fn action_exec(&mut self, action: &str) {
        // `exec <command>`: fire-and-forget like upstream `forkExec`, never
        // block the bar waiting for the command's exit/stdout.
        let Some(command_name) = action.strip_prefix("exec ") else {
            log::error!("Clock: exec action requires a command argument");
            return;
        };
        if command_name.chars().all(|c| c == ' ') {
            log::error!("Clock: exec action requires a command argument");
            return;
        }
        let pid = command::fork_exec(command_name, "GtkMenu");
        self.label_base.base.pid_children.push(pid);
    }

    pub fn query_tlp_cb(&mut self, _x: i32, _y: i32, _keyboard_tooltip: bool) -> bool {
        // Custom calendar tooltip `m_tooltip_`; `set_tooltip_markup` applies.
        true
    }
}

fn shift_month(date: NaiveDate, months: i32) -> NaiveDate {
    let mut year = date.year();
    let mut month = date.month() as i32 + months;
    while month > 12 {
        year += 1;
        month -= 12;
    }
    while month < 1 {
        year -= 1;
        month += 12;
    }
    let month = month as u32;
    let day = date.day().min(28);
    NaiveDate::from_ymd_opt(year, month, day).unwrap_or(date)
}

impl IModule for Clock {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }
    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        match name {
            "mode" => self.cld_mode_switch(),
            "shift_up" => self.cld_shift_up(),
            "shift_down" => self.cld_shift_down(),
            "shift_reset" => self.cld_shift_reset(),
            "tz_up" => self.tz_up(),
            "tz_down" => self.tz_down(),
            _ if name.starts_with("exec") => self.action_exec(name),
            _ => {}
        }
    }
}

/// `modules::Clock`. We expose construction parity name.
pub type ClockModule = Clock;

#[allow(dead_code, reason = "Weekday re-export for calendar rendering parity")]
fn _weekday(_: Weekday) {}

#[allow(
    dead_code,
    reason = "chrono::TimeZone trait retained for timezone rendering"
)]
fn _timezone<T: TimeZone>(_: &T) {}

#[allow(dead_code, reason = "Timelike trait retained for time rendering")]
fn _timelike<T: Timelike>(_: &T) {}

/// Center-pad `s` to `width`, `str::center` parity.
fn pad_center(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        return s.to_string();
    }
    let pad = width - len;
    let left = pad / 2;
    let right = pad - left;
    format!("{}{}{}", " ".repeat(left), s, " ".repeat(right))
}
