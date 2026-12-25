pub mod dispatcher;
pub mod gate;
pub mod parser;
pub mod security;

pub use dispatcher::{DispatchOutcome, dispatch};
pub use gate::authorize;
pub use parser::{ParsedCommand, parse_command, parse_command_with_options};
pub use security::{sanitize_display_text, scan_message, scan_text_with_limit};

#[cfg(test)]
mod tests {
    use super::*;
    use cel_plugin_api::{
        BotActions, BotError, BotMode, BotResult, Caller, CommandCategory, CommandScope,
        DenyReason, IncomingMessage, PluginContext, PluginEntry, PluginMeta,
    };
    use cel_types::SkipReason;
    use std::sync::{Arc, Mutex};

    struct MockActions {
        replies: Mutex<Vec<String>>,
        mode: Mutex<BotMode>,
    }

    impl BotActions for MockActions {
        fn send_text(&self, _chat_jid: &str, _text: &str) -> BotResult<()> {
            Ok(())
        }
        fn reply_text(&self, text: &str) -> BotResult<()> {
            self.replies.lock().unwrap().push(text.to_owned());
            Ok(())
        }
        fn react(&self, _emoji: &str) -> BotResult<()> {
            Ok(())
        }
        fn bot_name(&self) -> &str {
            "CelRustTest"
        }
        fn current_mode(&self) -> BotMode {
            *self.mode.lock().unwrap()
        }
        fn set_mode(&self, mode: BotMode) -> BotResult<()> {
            *self.mode.lock().unwrap() = mode;
            Ok(())
        }
        fn request_restart(&self) {}
        fn uptime_secs(&self) -> u64 {
            10
        }
    }

    #[test]
    fn parser_extracts_longest_prefix_and_args() {
        let prefixes = vec![".".to_owned(), "..".to_owned()];
        let parsed = parse_command("..ping fast now", &prefixes).unwrap();
        assert_eq!(parsed.prefix, "..");
        assert_eq!(parsed.command, "ping");
        assert_eq!(parsed.args, vec!["fast", "now"]);
        assert_eq!(parsed.query, "fast now");
    }

    #[test]
    fn parser_skips_non_command_text() {
        let prefixes = vec![".".to_owned()];
        assert_eq!(parse_command("halo", &prefixes).unwrap_err(), SkipReason::NoMatchingPrefix);
        assert_eq!(parse_command("   ", &prefixes).unwrap_err(), SkipReason::EmptyBody);
    }

    #[test]
    fn gate_enforces_mode_and_scope_reasons() {
        let meta = PluginMeta {
            scope: CommandScope::GroupOnly,
            owner_only: false,
            admin_only: true,
            ..PluginMeta::simple("kick", &["kick"], CommandCategory::Owner, "test")
        };

        let non_owner = Caller {
            sender_num: "628111".to_owned(),
            is_owner: false,
            is_group: false,
            ..Default::default()
        };

        // SelfOnly blocks non-owner silently
        assert_eq!(
            authorize(&non_owner, &meta, BotMode::SelfOnly).unwrap_err(),
            DenyReason::ModeRestricted(BotMode::SelfOnly)
        );

        // Public mode hits GroupOnly before AdminOnly
        assert_eq!(
            authorize(&non_owner, &meta, BotMode::Public).unwrap_err(),
            DenyReason::GroupOnly
        );

        // Group non-admin hits GroupAdminOnly
        let group_user = Caller {
            is_group: true,
            is_admin: false,
            ..non_owner.clone()
        };
        assert_eq!(
            authorize(&group_user, &meta, BotMode::Public).unwrap_err(),
            DenyReason::GroupAdminOnly
        );

        let group_admin = Caller {
            is_admin: true,
            ..group_user
        };
        assert!(authorize(&group_admin, &meta, BotMode::Public).is_ok());
    }

    #[test]
    fn parser_supports_optional_no_prefix_mode() {
        let prefixes = vec![".".to_owned()];
        let bare = parse_command_with_options("ping fast", &prefixes, true, false).unwrap();
        assert!(!bare.used_prefix);
        assert_eq!(bare.command, "ping");
        assert_eq!(bare.query, "fast");
        assert_eq!(
            parse_command_with_options("halo!", &prefixes, true, false).unwrap_err(),
            SkipReason::NoMatchingPrefix
        );
    }

    #[test]
    fn parser_supports_direct_and_prefixed_sigil_commands() {
        let prefixes = vec!["!".to_owned()];

        let bare = |body| parse_command_with_options(body, &prefixes, false, true).unwrap();
        let eval_direct = bare("> 1 + 1");
        assert_eq!(eval_direct.command, ">");
        assert_eq!(eval_direct.query, "1 + 1");
        assert_eq!(eval_direct.prefix, "");

        let exec_tight = bare("$ls -la");
        assert_eq!(exec_tight.command, "$");
        assert_eq!(exec_tight.query, "ls -la");

        let exec_prefixed = parse_command("!$ git status", &prefixes).unwrap();
        assert_eq!(exec_prefixed.command, "$");
        assert_eq!(exec_prefixed.query, "git status");
        assert_eq!(exec_prefixed.prefix, "!");

        let vps_direct = bare("~stat");
        assert_eq!(vps_direct.command, "~");
        assert_eq!(vps_direct.query, "stat");
        assert_eq!(vps_direct.prefix, "");
    }

    #[test]
    fn bare_sigils_are_plain_text_where_not_allowed() {
        let prefixes = vec!["!".to_owned()];
        for body in ["> kata dia gitu", "$5 aja bro", "~coret~"] {
            for no_prefix in [false, true] {
                assert_eq!(
                    parse_command_with_options(body, &prefixes, no_prefix, false).unwrap_err(),
                    SkipReason::NoMatchingPrefix,
                    "{body}"
                );
            }
        }
    }

    #[test]
    fn sandbox_catches_plugin_panic() {
        fn panicking(_ctx: &PluginContext) -> BotResult<()> {
            panic!("boom");
        }
        let entry = PluginEntry {
            meta: PluginMeta::simple("boom", &["boom"], CommandCategory::Tools, "panic test"),
            handler: panicking,
        };
        let actions = Arc::new(MockActions {
            replies: Mutex::new(Vec::new()),
            mode: Mutex::new(BotMode::SelfOnly),
        });
        let ctx = PluginContext {
            msg: IncomingMessage::default(),
            prefix: ".".to_owned(),
            command: "boom".to_owned(),
            args: Vec::new(),
            query: String::new(),
            plugins: Vec::new(),
            actions,
        };
        let res = cel_plugin_api::execute_isolated(&entry, &ctx);
        assert!(matches!(res, Err(BotError::PluginPanic { plugin: "boom", .. })));
    }
}
