{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.services.crystal-forge;
  tomlFormat = pkgs.formats.toml {};
  postgres_pkg = config.services.postgresql.package;
  # INVARIANT: The Nix CLI and nix-eval-jobs must use the same Nix library
  # version. The CF package exports that matching CLI with the native netrc
  # authority guard. Agent Basic reads must use this CLI before other PATH tools.
  evaluatorNix = pkgs.crystal-forge.default.evaluatorNix;

  # Recursively remove any null values so TOML generation won’t choke.
  stripNulls = v:
    if builtins.isAttrs v
    then lib.filterAttrs (_: vv: vv != null) (lib.mapAttrs (_: stripNulls) v)
    else if builtins.isList v
    then lib.filter (x: x != null) (map stripNulls v)
    else v;

  # Build the raw config first (your existing baseConfig logic, unchanged)
  baseConfigRaw =
    {}
    // lib.optionalAttrs (cfg.server.enable || (cfg.build.enable && !cfg.build.api_mode)) {
      database = {
        host = cfg.database.host;
        port = cfg.database.port;
        user = cfg.database.user;
        password =
          if cfg.database.passwordFile != null
          then "__PLACEHOLDER_PASSWORD__"
          else cfg.database.password;
        name = cfg.database.name;
      };
    }
    // lib.optionalAttrs cfg.server.enable {
      server =
        {
          host = cfg.server.host;
          port = cfg.server.port;
          eval_workers = cfg.server.eval_workers;
          eval_max_memory_mb = cfg.server.eval_max_memory_mb;
          eval_memory_reserve_mb = cfg.server.eval_memory_reserve_mb;
          eval_memory_max_percent = cfg.server.eval_memory_max_percent;
          eval_output_idle_timeout_secs = cfg.server.eval_output_idle_timeout_secs;
          eval_overall_timeout_secs = cfg.server.eval_overall_timeout_secs;
          eval_discovery_timeout_secs = cfg.server.eval_discovery_timeout_secs;
          eval_check_cache = cfg.server.eval_check_cache;
          auto_hardening_scans = cfg.server.auto_hardening_scans;
          allow_private_cache_test_targets =
            cfg.server.allow_private_cache_test_targets;
          attic_metrics_endpoints = cfg.server.attic_metrics_endpoints;
          trust_forwarded_builder_https =
            cfg.server.trust_forwarded_builder_https;
          notification_email_enabled = cfg.server.notificationEmail.enable;
          notification_email_external_delivery_allowed =
            cfg.server.notificationEmail.externalDeliveryAllowed;
          notification_email_endpoint = cfg.server.notificationEmail.endpoint;
          public_base_url = cfg.server.notificationEmail.publicBaseUrl;
          notification_email_allow_insecure_loopback =
            cfg.server.notificationEmail.allowInsecureLoopback;
          notification_email_provider_token_file =
            cfg.server.notificationEmail.providerTokenFile;
          notification_email_sender_address = cfg.server.notificationEmail.senderAddress;
          notification_email_sender_name = cfg.server.notificationEmail.senderName;
          notification_email_worker_interval_seconds =
            cfg.server.notificationEmail.workerIntervalSeconds;
          notification_email_max_attempts = cfg.server.notificationEmail.maxAttempts;
          notification_email_request_timeout_seconds =
            cfg.server.notificationEmail.requestTimeoutSeconds;
          notification_email_digest_schedule = cfg.server.notificationEmail.digestSchedule;
          session_last_seen_throttle_seconds =
            cfg.server.sessionLastSeenThrottleSeconds;
          session_retention_days = cfg.server.sessionRetentionDays;
          access_tokens_enable = cfg.server.accessTokens.enable;
          access_tokens_default_lifetime_days =
            cfg.server.accessTokens.defaultLifetimeDays;
          access_tokens_max_lifetime_days =
            cfg.server.accessTokens.maxLifetimeDays;
          mcp_enable = cfg.server.mcp.enable;
          mcp_public_url = cfg.server.mcp.publicUrl;
          trusted_proxy_cidrs = cfg.server.trustedProxyCidrs;
          remote_build_execution_strategy = cfg.build.remote_execution_strategy;
          source_delivery_mode = cfg.build.source_delivery_mode;
          source_archive_root = toString cfg.build.source_archive_root;
        }
        // lib.optionalAttrs (cfg.server.role_mapping != {}) {
          role_mapping = cfg.server.role_mapping;
        };
    }
    // lib.optionalAttrs cfg.client.enable {
      client = {
        server_host = cfg.client.server_host;
        server_port = cfg.client.server_port;
        private_key = agentPrivateKeyPath;
      };
    }
    // lib.optionalAttrs (cfg.deployment.cache_url
      != null
      || cfg.deployment.max_deployment_age_minutes != 30
      || !cfg.deployment.dry_run_first
      || cfg.deployment.fallback_to_local_build
      || cfg.deployment.deployment_timeout_minutes != 60
      || cfg.deployment.deployment_poll_interval != "15m"
      || cfg.deployment.post_agent_start_deployment_delay != 60) {
      deployment =
        {
          max_deployment_age_minutes = cfg.deployment.max_deployment_age_minutes;
          dry_run_first = cfg.deployment.dry_run_first;
          fallback_to_local_build = cfg.deployment.fallback_to_local_build;
          deployment_timeout_minutes = cfg.deployment.deployment_timeout_minutes;
          deployment_poll_interval = cfg.deployment.deployment_poll_interval;
          post_agent_start_deployment_delay = cfg.deployment.post_agent_start_deployment_delay;
          require_sigs = cfg.deployment.require_sigs;
          strategy = cfg.deployment.deployment_strategy;
        }
        // lib.optionalAttrs (cfg.deployment.cache_url != null) {
          cache_url = cfg.deployment.cache_url;
          cache_public_key = cfg.deployment.cache_public_key;
        };
    }
    // lib.optionalAttrs (cfg.systems != []) {
      # NOTE: systems’ items can include null fields by default (e.g., flake_name, desired_target, server_public_key)
      # We’ll strip them globally via stripNulls below.
      systems = cfg.systems;
    }
    // lib.optionalAttrs cfg.server.enable {
      flakes = {
        watched = cfg.flakes.watched;
        flake_polling_interval = cfg.flakes.flake_polling_interval;
        commit_evaluation_interval = cfg.flakes.commit_evaluation_interval;
        build_processing_interval = cfg.flakes.build_processing_interval;
      };
    }
    // lib.optionalAttrs (cfg.environments != []) {
      environments = cfg.environments;
    }
    // lib.optionalAttrs cfg.build.enable {
      build =
        {
          # New concurrency control
          max_concurrent_derivations = cfg.build.max_concurrent_derivations;
          max_jobs = cfg.build.max_jobs;
          cores_per_job = cfg.build.cores_per_job;

          # Binary cache and network
          use_substitutes = cfg.build.use_substitutes;
          offline = cfg.build.offline;

          # Timing
          poll_interval = cfg.build.poll_interval;
          max_silent_time = cfg.build.max_silent_time;
          timeout = cfg.build.timeout;

          # Security
          sandbox = cfg.build.sandbox;

          # Systemd isolation
          use_systemd_scope = cfg.build.use_systemd_scope;
        }
        // lib.optionalAttrs (cfg.build.systemd_memory_max != null) {
          systemd_memory_max = cfg.build.systemd_memory_max;
        }
        // lib.optionalAttrs (cfg.build.systemd_cpu_quota != null) {
          systemd_cpu_quota = cfg.build.systemd_cpu_quota;
        }
        // lib.optionalAttrs (cfg.build.systemd_timeout_stop_sec != null) {
          systemd_timeout_stop_sec = cfg.build.systemd_timeout_stop_sec;
        }
        // lib.optionalAttrs (cfg.build.systemd_properties != []) {
          systemd_properties = cfg.build.systemd_properties;
        };
    }
    // lib.optionalAttrs cfg.build.enable {
      builder =
        {
          enable_api_mode = cfg.build.api_mode;
          supported_execution_strategies = cfg.build.supported_execution_strategies;
          source_mirror_root = toString cfg.build.source_mirror_root;
          source_worktree_root = toString cfg.build.source_worktree_root;
          cleanup_source_worktrees = cfg.build.cleanup_source_worktrees;
          allow_import_from_derivation = cfg.build.allow_import_from_derivation;
          cve_scanning_enabled = cfg.build.cve_scanning_enabled;
        }
        // lib.optionalAttrs cfg.build.api_mode {
          private_key_path =
            if cfg.build.api_key_file != null
            then toString cfg.build.api_key_file
            else "/var/lib/crystal-forge/builder-api.key";
          server_url = cfg.build.server_url;
        };
    }
    // lib.optionalAttrs (cfg.auth.ssh_key_path
      != null
      || cfg.auth.netrc_path
      != null
      || cfg.auth.ssh_known_hosts_path != null
      || cfg.auth.ssh_disable_strict_host_checking) {
      auth =
        lib.optionalAttrs (cfg.auth.ssh_key_path != null) {
          ssh_key_path = toString cfg.auth.ssh_key_path;
        }
        // lib.optionalAttrs (cfg.auth.ssh_known_hosts_path != null) {
          ssh_known_hosts_path = toString cfg.auth.ssh_known_hosts_path;
        }
        // lib.optionalAttrs (cfg.auth.netrc_path != null) {
          netrc_path = toString cfg.auth.netrc_path;
        }
        // lib.optionalAttrs cfg.auth.ssh_disable_strict_host_checking {
          ssh_disable_strict_host_checking =
            cfg.auth.ssh_disable_strict_host_checking;
        };
    }
    // {
      vulnix =
        {
          timeout = cfg.vulnix.timeout;
          max_retries = cfg.vulnix.max_retries;
          enable_whitelist = cfg.vulnix.enable_whitelist;
          extra_args = cfg.vulnix.extra_args;
          poll_interval = cfg.vulnix.poll_interval;
        }
        // lib.optionalAttrs (cfg.vulnix.whitelist_path != null) {
          whitelist_path = toString cfg.vulnix.whitelist_path;
        };
    }
    // lib.optionalAttrs
    (cfg.cache.push_to != null || cfg.cache.cache_type != "Nix") {
      cache =
        {
          cache_type = cfg.cache.cache_type;
          push_after_build = cfg.cache.push_after_build;
          parallel_uploads = cfg.cache.parallel_uploads;
          max_retries = cfg.cache.max_retries;
          retry_delay_seconds = cfg.cache.retry_delay_seconds;
          force_repush = cfg.cache.force_repush;
          require_sigs = cfg.deployment.require_sigs;
          attic_ignore_upstream_cache_filter =
            cfg.cache.attic_ignore_upstream_cache_filter;
          attic_jobs = cfg.cache.attic_jobs;
        }
        // lib.optionalAttrs (cfg.cache.push_to != null) {
          push_to = cfg.cache.push_to;
        }
        // lib.optionalAttrs (cfg.cache.signing_key != null) {
          signing_key = toString cfg.cache.signing_key;
        }
        // lib.optionalAttrs (cfg.cache.compression != null) {
          compression = cfg.cache.compression;
        }
        // lib.optionalAttrs (cfg.cache.push_filter != null) {
          push_filter = cfg.cache.push_filter;
        }
        // lib.optionalAttrs (cfg.cache.s3_region != null) {
          s3_region = cfg.cache.s3_region;
        }
        // lib.optionalAttrs (cfg.cache.s3_profile != null) {
          s3_profile = cfg.cache.s3_profile;
        }
        // lib.optionalAttrs (cfg.cache.attic_token != null) {
          attic_token = cfg.cache.attic_token;
        }
        // lib.optionalAttrs (cfg.cache.attic_cache_name != null) {
          attic_cache_name = cfg.cache.attic_cache_name;
        };
    };

  # Now sanitize away any nulls before TOML generation
  baseConfig = stripNulls baseConfigRaw;

  rawConfigFile = tomlFormat.generate "crystal-forge-config.toml" baseConfig;

  serverConfigPath = "/var/lib/crystal-forge/config.toml";
  # Generated on first start when client.private_key is unset, like the builder API key.
  generatedAgentKeyPath = "/var/lib/crystal-forge-agent/agent.key";
  agentPrivateKeyPath =
    if cfg.client.private_key != null
    then toString cfg.client.private_key
    else generatedAgentKeyPath;
  agentConfigPath = "/var/lib/crystal-forge-agent/config.toml";

  makeConfigScript = {
    destPath,
    includeServerStateSetup ? false,
    includeBuilderApiKeySetup ? false,
  }:
    pkgs.writeShellScript "generate-crystal-forge-config-${
      lib.replaceStrings ["/" "."] ["-" "-"] destPath
    }" ''
      set -euo pipefail
      generatedConfigPath="${destPath}"

      mkdir -p "$(dirname "$generatedConfigPath")"
      cp "${rawConfigFile}" "$generatedConfigPath"

      ${lib.optionalString (cfg.database.passwordFile != null) ''
        if [ -f "${cfg.database.passwordFile}" ]; then
          PASSWORD=$(cat "${cfg.database.passwordFile}")
          ${pkgs.gnused}/bin/sed -i "s|__PLACEHOLDER_PASSWORD__|$PASSWORD|" "$generatedConfigPath"
        else
          echo "ERROR: Password file not found: ${cfg.database.passwordFile}" >&2
          exit 1
        fi
      ''}

      ${lib.optionalString (cfg.cache.cache_type == "Attic") ''
        if [ -f "${cfg.env-file}" ]; then
          echo "Loading Attic token from ${cfg.env-file}..."
          # shellcheck disable=SC1090
          source ${cfg.env-file}
          if [ -n "$ATTIC_TOKEN" ]; then
            echo "Injecting dynamic ATTIC_TOKEN into config..."
            if grep -q "attic_token" "$generatedConfigPath"; then
              ${pkgs.gnused}/bin/sed -i 's|attic_token = .*|attic_token = "'"$ATTIC_TOKEN"'"|' "$generatedConfigPath"
            else
              ${pkgs.gnused}/bin/sed -i '/^\[cache\]/a attic_token = "'"$ATTIC_TOKEN"'"' "$generatedConfigPath"
            fi
            echo "✅ Attic token injected successfully"
          else
            echo "⚠️  ATTIC_TOKEN not found in ${cfg.env-file}"
          fi
        else
          echo "⚠️  ${cfg.env-file} not found - using static attic_token from config"
        fi
      ''}

      ${lib.optionalString (includeServerStateSetup
        && cfg.auth.ssh_key_path == null
        && (cfg.build.enable || cfg.server.enable)) ''
        SSH_KEY_PATH="/var/lib/crystal-forge/.ssh/id_ed25519"

        # Fix SSH key permissions before any operations (if key exists)
        if [ -f "$SSH_KEY_PATH" ]; then
          if [ -w "$SSH_KEY_PATH" ]; then
            chmod 600 "$SSH_KEY_PATH"
          else
            echo "Skipping SSH key permission fix for read-only key: $SSH_KEY_PATH"
          fi
        fi

        if [ ! -f "$SSH_KEY_PATH" ]; then
          echo "Generating SSH key for Crystal Forge Git authentication..."
          ${pkgs.openssh}/bin/ssh-keygen -t ed25519 -f "$SSH_KEY_PATH" -N "" -C "crystal-forge@$(${pkgs.nettools}/bin/hostname)"
          chown crystal-forge:crystal-forge "$SSH_KEY_PATH" "$SSH_KEY_PATH.pub"
          chmod 600 "$SSH_KEY_PATH"
          chmod 644 "$SSH_KEY_PATH.pub"
          echo "SSH key generated at $SSH_KEY_PATH"
          echo "Public key for Git repository setup:"
          cat "$SSH_KEY_PATH.pub"
        fi

        ${pkgs.gnused}/bin/sed -i '/\[auth\]/a ssh_key_path = "/var/lib/crystal-forge/.ssh/id_ed25519"' "$generatedConfigPath"
      ''}

      ${lib.optionalString (includeBuilderApiKeySetup && cfg.build.enable && cfg.build.api_mode && cfg.build.api_key_file == null) ''
        BUILDER_API_KEY_PATH="/var/lib/crystal-forge/builder-api.key"

        # cf-keygen uses path.with_extension("pub"), so builder-api.key -> builder-api.pub
        BUILDER_API_PUB_PATH="''${BUILDER_API_KEY_PATH%.key}.pub"

        if [ ! -f "$BUILDER_API_KEY_PATH" ]; then
          echo "Generating builder API key for Crystal Forge API mode..."
          ${pkgs.crystal-forge.default.cf-keygen-drv}/bin/cf-keygen -y -f "$BUILDER_API_KEY_PATH"
          echo "Builder API key generated at $BUILDER_API_KEY_PATH"
          echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
          echo "📋 BUILDER REGISTRATION REQUIRED"
          echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
          echo ""
          echo "Register this builder in the Crystal Forge UI with the following public key:"
          echo ""
          cat "$BUILDER_API_PUB_PATH"
          echo ""
          echo "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
        fi

        # Always normalize permissions (even if key already existed)
        chown crystal-forge:crystal-forge "$BUILDER_API_KEY_PATH"
        chmod 600 "$BUILDER_API_KEY_PATH"

        if [ -f "$BUILDER_API_PUB_PATH" ]; then
          chown crystal-forge:crystal-forge "$BUILDER_API_PUB_PATH"
          chmod 644 "$BUILDER_API_PUB_PATH"
        fi
      ''}

      chmod 600 "$generatedConfigPath"
    '';

  configScriptServer = makeConfigScript {
    destPath = serverConfigPath;
    includeServerStateSetup = true;
    includeBuilderApiKeySetup = false;
  };

  configScriptBuilder = makeConfigScript {
    destPath = serverConfigPath;
    includeServerStateSetup = true;
    includeBuilderApiKeySetup = true;
  };

  configScriptAgent = makeConfigScript {
    destPath = agentConfigPath;
    includeServerStateSetup = false;
    includeBuilderApiKeySetup = false;
  };

  # Each service script references only the component derivation that provides
  # the binary it executes. Referencing an aggregate package instead would put
  # unrelated components in the unit's closure, so any change to any component
  # would rebuild and re-copy this closure.
  #
  #   serverScript                 server                  -> cfg.server.package
  #   hardeningWorkerScript        hardening-worker        -> cfg.server.package
  #   configInspectorWorkerScript  config-inspector-worker -> cfg.server.package
  #   builderScript                builder                 -> cfg.build.package
  #   agentScript                  agent                   -> cfg.client.package
  #   builder API key setup        cf-keygen               -> cf-keygen-drv
  #   agent key setup (preStart)   cf-keygen               -> cf-keygen-drv
  #
  # INVARIANT: a script may only run binaries provided by the package it
  # references. Adding a binary invocation here requires confirming that the
  # referenced package actually installs it.
  serverScript = pkgs.writeShellScript "crystal-forge-server" ''
    export CRYSTAL_FORGE_CONFIG="${serverConfigPath}"

    ${lib.optionalString (cfg.cache.encryption_key_file != null) ''
      if [ -f "${cfg.cache.encryption_key_file}" ]; then
        export CRYSTAL_FORGE_CACHE_ENCRYPTION_KEY="$(cat "${cfg.cache.encryption_key_file}")"
      else
        echo "ERROR: Cache encryption key file not found: ${cfg.cache.encryption_key_file}" >&2
        exit 1
      fi
    ''}

    ${lib.optionalString (cfg.server.oidc.clientSecretFile != null) ''
      if [ -f "${cfg.server.oidc.clientSecretFile}" ]; then
        export CRYSTAL_FORGE_OIDC_CLIENT_SECRET="$(cat "${cfg.server.oidc.clientSecretFile}")"
      else
        echo "ERROR: OIDC client secret file not found: ${cfg.server.oidc.clientSecretFile}" >&2
        exit 1
      fi
    ''}

    exec ${cfg.server.package}/bin/server "$@"
  '';

  hardeningWorkerScript = pkgs.writeShellScript "crystal-forge-hardening-worker" ''
    export CRYSTAL_FORGE_CONFIG="${serverConfigPath}"
    exec ${cfg.server.package}/bin/hardening-worker "$@"
  '';

  configInspectorWorkerScript = pkgs.writeShellScript "crystal-forge-config-inspector-worker" ''
    export CRYSTAL_FORGE_CONFIG="${serverConfigPath}"

    ${lib.optionalString (cfg.cache.encryption_key_file != null) ''
      if [ -f "${cfg.cache.encryption_key_file}" ]; then
        export CRYSTAL_FORGE_CACHE_ENCRYPTION_KEY="$(cat "${cfg.cache.encryption_key_file}")"
      else
        echo "ERROR: Cache encryption key file not found: ${cfg.cache.encryption_key_file}" >&2
        exit 1
      fi
    ''}

    exec ${cfg.server.package}/bin/config-inspector-worker "$@"
  '';

  builderScript = pkgs.writeShellScript "crystal-forge-builder" ''
    set -euo pipefail
    export CRYSTAL_FORGE_CONFIG="${serverConfigPath}"
    export TMPDIR="/var/lib/crystal-forge/tmp"
    export HOME="/var/lib/crystal-forge"

    ${lib.optionalString (cfg.cache.encryption_key_file != null) ''
      if [ -f "${cfg.cache.encryption_key_file}" ]; then
        export CRYSTAL_FORGE_CACHE_ENCRYPTION_KEY="$(cat "${cfg.cache.encryption_key_file}")"
      else
        echo "ERROR: Cache encryption key file not found: ${cfg.cache.encryption_key_file}" >&2
        exit 1
      fi
    ''}

    cleanup_old_builds() {
      find /var/lib/crystal-forge/workdir -name "result*" -type l -mtime +1 -delete 2>/dev/null || true
      find /var/lib/crystal-forge/tmp -type f -mtime +1 -delete 2>/dev/null || true
    }
    trap cleanup_old_builds EXIT INT TERM

    mkdir -p /var/lib/crystal-forge/workdir
    cd /var/lib/crystal-forge/workdir
    cleanup_old_builds
    exec ${cfg.build.package}/bin/builder "$@"
  '';

  agentScript = pkgs.writeShellScript "crystal-forge-agent" ''
    export CRYSTAL_FORGE_CONFIG="${agentConfigPath}"
    exec ${cfg.client.package}/bin/agent "$@"
  '';
in {
  options.services.crystal-forge = {
    enable = lib.mkEnableOption "Crystal Forge service(s)";

    log_level = lib.mkOption {
      type = lib.types.enum ["off" "error" "warn" "info" "debug" "trace"];
      default = "info";
      description = "Log level for Crystal Forge services";
    };

    configPath = lib.mkOption {
      type = lib.types.path;
      default = serverConfigPath;
      readOnly = true;
      description = "Path to the generated config.toml file";
    };

    local-database = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Enable local PostgreSQL setup for Crystal Forge";
    };

    database = {
      host = lib.mkOption {
        type = lib.types.str;
        default = "/run/postgresql";
        description = "Database host (use socket path for local connections)";
      };
      port = lib.mkOption {
        type = lib.types.port;
        default = 5432;
        description = "Database port";
      };
      user = lib.mkOption {
        type = lib.types.str;
        default = "crystal_forge";
        description = "Database user";
      };
      password = lib.mkOption {
        type = lib.types.str;
        default = "password";
        description = "Database password (only used if passwordFile is null)";
      };
      passwordFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Path to file containing database password";
      };
      name = lib.mkOption {
        type = lib.types.str;
        default = "crystal_forge";
        description = "Database name";
      };
    };

    flakes = {
      watched = lib.mkOption {
        type = lib.types.listOf (lib.types.submodule {
          options = {
            name = lib.mkOption {
              type = lib.types.str;
              description = "Name identifier for the flake";
            };
            repo_url = lib.mkOption {
              type = lib.types.str;
              description = "Repository URL of the flake";
            };
            auto_poll = lib.mkOption {
              type = lib.types.bool;
              description = "Automatically poll for new commits";
            };
            branch = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              description = "Git branch to track (defaults to 'main' if not specified)";
            };
            initial_commit_depth = lib.mkOption {
              type = lib.types.int;
              default = 5;
              description = "How many commits in the past to monitor when initializing the flake monitor";
            };
          };
        });
        default = [];
        description = "List of flakes to watch for changes";
        example = [
          {
            name = "dotfiles";
            repo_url = "git+https://gitlab.com/usmcamp0811/dotfiles";
            auto_poll = false;
          }
        ];
      };
      flake_polling_interval = lib.mkOption {
        type = lib.types.str;
        default = "10m";
        description = "Interval between flake polling checks";
      };
      commit_evaluation_interval = lib.mkOption {
        type = lib.types.str;
        default = "1m";
        description = "Interval between commit evaluation checks";
      };
      build_processing_interval = lib.mkOption {
        type = lib.types.str;
        default = "1m";
        description = "Interval between build processing checks";
      };
    };

    auth = {
      ssh_key_path = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Path to SSH private key for Git authentication. If null, SSH keys will be generated automatically.";
      };
      ssh_known_hosts_path = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Path to SSH known_hosts file. If null, defaults to /var/lib/crystal-forge/.ssh/known_hosts";
      };
      netrc_path = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Path to .netrc file for HTTPS Git authentication. If null, defaults to /var/lib/crystal-forge/.netrc";
      };
      ssh_disable_strict_host_checking = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to disable strict host key checking for SSH";
      };
    };

    dashboards = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = lib.mdDoc ''
          Enable Crystal Forge Grafana dashboards.

          This will:
          - Enable Grafana if not already enabled
          - Configure a PostgreSQL datasource for Crystal Forge
          - Provision the Crystal Forge monitoring dashboard

          Can be enabled on any host (with or without server/builder).
        '';
      };

      datasource = {
        name = lib.mkOption {
          type = lib.types.str;
          default = "Crystal Forge PostgreSQL";
          description = "Name for the Grafana datasource";
        };

        host = lib.mkOption {
          type = lib.types.str;
          default = cfg.database.host;
          defaultText =
            lib.literalExpression "config.services.crystal-forge.database.host";
          description = "PostgreSQL host for Grafana to connect to";
        };

        port = lib.mkOption {
          type = lib.types.port;
          default = cfg.database.port;
          defaultText =
            lib.literalExpression "config.services.crystal-forge.database.port";
          description = "PostgreSQL port for Grafana to connect to";
        };

        database = lib.mkOption {
          type = lib.types.str;
          default = cfg.database.name;
          defaultText =
            lib.literalExpression "config.services.crystal-forge.database.name";
          description = "Database name for Grafana to connect to";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = "grafana";
          description = "Database user for Grafana datasource";
        };

        passwordFile = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          description = lib.mdDoc ''
            Path to file containing the database password for Grafana.

            If null, Grafana will attempt to connect without a password
            (works for socket connections with peer auth).
          '';
        };

        sslMode = lib.mkOption {
          type =
            lib.types.enum ["disable" "require" "verify-ca" "verify-full"];
          default = "disable";
          description = "SSL mode for PostgreSQL connection";
        };
      };

      grafana = {
        provision = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = lib.mdDoc ''
            Whether to use Grafana provisioning for dashboards.

            When true, dashboards are managed declaratively by NixOS.
            When false, you must manually configure the datasource and import dashboards.
          '';
        };

        disableDeletion = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Prevent deletion of provisioned dashboards from Grafana UI";
        };
      };
    };
    build = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = cfg.server.enable;
        description = "Crystal Forge Builder";
      };

      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.crystal-forge.default.cf-builder-drv;
        defaultText = lib.literalExpression "pkgs.crystal-forge.default.cf-builder-drv";
        description = lib.mdDoc ''
          Package providing the `builder` binary.
        '';
      };

      # === BUILD CONCURRENCY SETTINGS ===

      max_concurrent_derivations = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = lib.mdDoc ''
          Maximum number of concurrent nix-store --realise processes.

          This controls how many builds Crystal Forge runs in parallel across
          the entire system.

          **Formula for CPU usage:**
          ```
          Max CPU = max_concurrent_derivations × max_jobs × cores_per_job
          ```

          **Default**: 1 (very conservative - one build at a time)

          **Recommended values by system:**
          - 4-8 cores: 1-2
          - 16 cores: 2-3
          - 32 cores: 3-4
          - 64+ cores: 4-8

          ⚠️  Too high = system overload and slowdown
        '';
        example = 3;
      };

      max_jobs = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = lib.mdDoc ''
          Number of parallel derivations within each nix-store process.

          Passed as `--max-jobs` to Nix. This is NOT cores per build - it's
          how many different derivations can build simultaneously within a
          single build process.

          **Default**: 1 (sequential derivations within each build)

          **Example**: If max_jobs=2, a single build process can compile
          two different packages at the same time.

          **Recommended values:**
          - Conservative: 1 (one derivation at a time)
          - Moderate: 2-3 (some parallelism)
          - Aggressive: 4-6 (high parallelism, needs many cores)

          ⚠️  Total parallelism = max_concurrent_derivations × max_jobs
        '';
        example = 2;
      };

      cores_per_job = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 0;
        description = lib.mdDoc ''
          Number of CPU cores each derivation build can use.

          Passed as `--cores` to Nix. Controls how many cores a single
          derivation (e.g., compiling a package) can utilize.

          **Special value 0**: Unrestricted - each derivation can use all
          available cores. This is the Nix default and works well when
          max_concurrent_derivations = 1.

          **Default**: 0 (unrestricted for single builds)

          **Recommended values:**
          - If max_concurrent_derivations = 1: 0 (let it use all cores)
          - If max_concurrent_derivations > 1: Set to avoid oversubscription

          **Formula to avoid oversubscription:**
          ```
          cores_per_job ≤ total_cores / (max_concurrent_derivations × max_jobs)
          ```

          **Example on 32-core system:**
          - max_concurrent_derivations=3, max_jobs=2 → cores_per_job=4
          - (3 × 2 × 4 = 24 cores, leaves 8 for system)

          ⚠️  If 0 with max_concurrent_derivations > 1, you'll oversubscribe CPUs!
        '';
        example = 4;
      };

      # === BINARY CACHE SETTINGS ===

      use_substitutes = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Whether to use binary substitutes/caches.

          When true, Nix will download pre-built packages from caches
          instead of building them locally.

          **Recommended**: true (much faster builds)
          **Disable if**: Testing local builds or working offline
        '';
      };

      offline = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = lib.mdDoc ''
          Disable substitutes, remote builders and substitution fallback during
          Nix realization. Overrides use_substitutes and inherited acquisition
          settings. Uses options supported by nix-store and the modern Nix CLI.

          Required sources must already be available locally. Missing inputs
          cannot be obtained from substitutes or remote builders. This option
          is not an OS network firewall: isolate fixed-output derivations at
          the host boundary when a complete network prohibition is required.
          Builder API communication and cache publication are not disabled.
        '';
      };

      # === TIMING SETTINGS ===

      poll_interval = lib.mkOption {
        type = lib.types.str;
        default = "5m";
        description = lib.mdDoc ''
          Interval between checking for new build jobs.

          How often the build coordinator checks the database for new
          derivations to build.

          **Default**: "5m" (5 minutes)
          **For active development**: "5s" (5 seconds)
          **For production**: "1m" - "5m"

          Format: duration string (e.g., "30s", "5m", "1h")
        '';
        example = "30s";
      };

      max_silent_time = lib.mkOption {
        type = lib.types.str;
        default = "1h";
        description = lib.mdDoc ''
          Maximum time a build can be silent before timing out.

          If a build produces no output for this duration, it will be
          killed. Prevents hung builds from consuming resources.

          **Default**: "1h" (1 hour)

          **Adjust for:**
          - Large builds (Firefox, Chromium): "2h" or more
          - Small packages: "30m"

          Format: duration string (e.g., "30m", "2h")
        '';
        example = "2h";
      };

      timeout = lib.mkOption {
        type = lib.types.str;
        default = "2h";
        description = lib.mdDoc ''
          Maximum total time for a build before timing out.

          The absolute maximum time any build can run, regardless of
          whether it's producing output.

          **Default**: "2h" (2 hours)

          **Adjust for:**
          - Very large builds (LLVM, WebKit): "6h" or more
          - Typical packages: "1h" - "3h"

          Format: duration string (e.g., "1h", "6h")
        '';
        example = "6h";
      };

      # === SECURITY SETTINGS ===

      sandbox = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Enable sandbox for builds.

          When true, builds run in an isolated environment with restricted
          network and filesystem access. This is a security best practice.

          **Recommended**: true (always)
          **Disable only if**: Build requires network access (rare, usually wrong)
        '';
      };

      # === SYSTEMD RESOURCE ISOLATION ===

      use_systemd_scope = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Whether to use systemd-run for resource isolation.

          When enabled, each build runs in a systemd scope with enforced
          resource limits (memory, CPU). This prevents runaway builds from
          taking down the entire system.

          **Benefits:**
          - Memory limits prevent OOM kills of main process
          - CPU quotas prevent one build from starving others
          - Automatic cleanup of build processes

          **Requires**: systemd (works on NixOS, most Linux distros)

          **Fallback**: If systemd-run fails, builds run directly

          **Recommended**: true (critical for production)
        '';
      };

      systemd_memory_max = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = "32G";
        description = lib.mdDoc ''
          Memory limit for each build scope.

          Maximum amount of RAM a single build scope can use. When
          exceeded, the scope's processes will be OOM-killed, protecting
          the main Crystal Forge process.

          **Formula:**
          ```
          Total memory usage ≤ max_concurrent_derivations × systemd_memory_max
          ```

          **Default**: "32G" (32 GB per build)

          **Recommended values:**
          - 16GB system: "4G" per build
          - 32GB system: "8G" - "16G" per build
          - 64GB system: "16G" - "32G" per build
          - 128GB+ system: "32G" - "64G" per build

          **Large builds (LLVM, Chromium)**: May need 16GB+

          Format: suffixed size (e.g., "4G", "2048M", "8192M")

          Set to `null` to disable memory limits (not recommended).
        '';
        example = "16G";
      };

      systemd_cpu_quota = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = 800;
        description = lib.mdDoc ''
          CPU quota for each build scope as percentage.

          Limits the total CPU time available to an entire build scope
          (which may run multiple derivations via max_jobs).

          **Value**: Percentage × 100 (e.g., 400 = 4 cores, 800 = 8 cores)

          **Default**: 800 (8 cores per build scope)

          **Formula for setting:**
          ```
          systemd_cpu_quota ≥ (max_jobs × cores_per_job) × 100
          ```

          **Example:**
          - max_jobs=2, cores_per_job=4 → systemd_cpu_quota should be ≥ 800

          **Recommended values:**
          - Small systems: 200-400 (2-4 cores per build)
          - Medium systems: 400-800 (4-8 cores per build)
          - Large systems: 800-1200 (8-12 cores per build)

          ⚠️  If too low, builds will be throttled even if cores are free

          Set to `null` to disable CPU quotas (not recommended).
        '';
        example = 600;
      };

      systemd_timeout_stop_sec = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = 600;
        description = lib.mdDoc ''
          Timeout for systemd scope stop operation in seconds.

          How long systemd will wait for a build scope to stop gracefully
          before force-killing it.

          **Default**: 600 (10 minutes)

          **Recommended values:**
          - Quick builds: 300 (5 minutes)
          - Normal builds: 600 (10 minutes)
          - Large builds: 900 (15 minutes)

          ⚠️  Too short = premature kills during cleanup
          ⚠️  Too long = delays in canceling stuck builds
        '';
        example = 900;
      };

      systemd_properties = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = ["MemorySwapMax=2G" "TasksMax=3000"];
        description = lib.mdDoc ''
          Additional systemd properties to set for build scopes.

          These are passed as `--property` arguments to systemd-run.
          Only certain properties are valid for scopes.

          **Default properties:**
          - `MemorySwapMax=2G`: Limit swap usage
          - `TasksMax=3000`: Limit number of processes/threads

          **Valid property prefixes for scopes:**
          - Memory* (MemoryMax, MemorySwapMax, MemoryHigh, etc.)
          - CPU* (CPUQuota, CPUWeight, etc.)
          - Tasks* (TasksMax)
          - IO* (IOWeight, IOReadBandwidthMax, etc.)
          - Kill* (KillMode, KillSignal)
          - OOM* (OOMPolicy, OOMScoreAdjust)
          - Device* (DevicePolicy, DeviceAllow)
          - IPAccounting* (IPAccounting, IPAddressAllow, etc.)

          **Note**: Service-only properties (Environment, Restart,
          WorkingDirectory) are ignored for scopes.
        '';
        example = ["MemorySwapMax=4G" "TasksMax=5000" "IOWeight=100" "CPUWeight=100"];
      };

      # === BUILDER API MODE ===

      api_mode = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Use builder API mode.

          Crystal Forge builders are API-only. The builder authenticates to
          the Crystal Forge server using a private key and never connects
          directly to the database.

          **Benefits:**
          - No database credentials needed on builder machines
          - Better security isolation
          - Supports distributed builds across networks
          - Builder registration via server UI

          **Default**: true

          The builder API key will be auto-generated on first start unless
          `api_key_file` is set. Register the builder using the public key in
          the Crystal Forge UI.

          Setting this to false is not supported. It is retained only to make
          old configurations fail evaluation with a clear migration message.
        '';
      };

      api_key_file = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = lib.mdDoc ''
          Path to builder API private key.

          If null, the module will auto-generate a key at
          `/var/lib/crystal-forge/builder-api.key` on first start.

          **Auto-generation behavior:**
          - Key is generated using `cf-keygen -y`
          - Public key is displayed in systemd logs for registration
          - Key has 0600 permissions for security

          **Manual key provision:**
          Set this option to use a pre-existing key file.

          **Note**: Builder API mode is required.
        '';
        example = "/run/secrets/crystal-forge-builder-key";
      };

      server_url = lib.mkOption {
        type = lib.types.str;
        default = "http://127.0.0.1:3000";
        description = lib.mdDoc ''
          Crystal Forge server URL for builder API mode.

          The builder connects to this endpoint to:
          - Authenticate using its private key
          - Fetch build jobs
          - Submit build results

          **Default**: "http://127.0.0.1:3000" (local server)

          **Examples:**
          - Local: "http://127.0.0.1:3000"
          - Same network: "http://crystal-forge.local:3000"
          - Remote: "https://crystal-forge.example.com"

          **Note**: Builder API mode is required.
        '';
        example = "https://crystal-forge.example.com";
      };

      remote_execution_strategy = lib.mkOption {
        type = lib.types.enum ["server_derivation" "source_re_evaluate_verified"];
        default = "source_re_evaluate_verified";
        description = lib.mdDoc ''
          Default remote build execution strategy for API builders.

          - `source_re_evaluate_verified` (recommended default): the server
            records the expected toplevel `.drvPath`; the builder obtains the
            source (via `source_delivery_mode`), evaluates the flake locally,
            and only builds when its locally evaluated `.drvPath` matches the
            server-authorized value. Provides a cryptographic build-plan
            integrity check (`derivation_mismatch` hard failure). With
            `server_bundled_archive` delivery the builder requires no Git
            credentials and no Attic/binary cache before the build starts.

          - `server_derivation`: the server evaluates and provides the
            authoritative `.drv`; the builder streams the `.drv` closure
            archive from the CF server and imports it locally before building.
            Simpler but provides no builder-side derivation identity check.
            Use when the builder cannot run `nix eval`.

          Builders must advertise support for whichever strategy is selected via
          `supported_execution_strategies`.
        '';
      };

      supported_execution_strategies = lib.mkOption {
        type = lib.types.listOf (
          lib.types.enum ["server_derivation" "source_re_evaluate_verified"]
        );
        default = ["source_re_evaluate_verified"];
        description = lib.mdDoc ''
          Remote build strategies this builder will accept. Jobs using a strategy
          not listed here are rejected explicitly (no silent fallback).
        '';
        example = ["server_derivation" "source_re_evaluate_verified"];
      };

      source_delivery_mode = lib.mkOption {
        type = lib.types.enum ["local_git_worktree" "server_bundled_archive"];
        default = "server_bundled_archive";
        description = lib.mdDoc ''
          How the builder obtains the flake source for
          `source_re_evaluate_verified` builds.

          - `server_bundled_archive` (required for evaluator contract version
            1): the server publishes one canonical tracked-tree tar artifact
            during authoritative evaluation. The builder downloads the exact
            bytes through an authenticated endpoint, verifies the authorized size
            and SHA-256 digest, and extracts them to a job-scoped directory.
            Contract version 1 accepts 40-character SHA-1 Git object IDs and
            rejects SHA-256 Git object IDs before mirror initialization.

            Note: only the top-level repository is bundled. Locked flake inputs
            (nixpkgs, etc.) must be reachable via Nix substituters or already
            present in the builder's Nix store.

          - `local_git_worktree`: reserved for a future evaluator contract. The
            server rejects this mode before a version-1 job is claimed.

          This option is written to the server config and controls what the
          server sends in job manifests. Ignored when
          `remote_execution_strategy` is `server_derivation`.
        '';
      };

      source_archive_root = lib.mkOption {
        type = lib.types.path;
        default = "/var/lib/crystal-forge/source-archives";
        description = lib.mdDoc ''
          Root directory on the server where canonical source publication data
          is stored for `server_bundled_archive` delivery.

          Layout under this directory:
          - `mirrors/<mirror_id>.git`: shared bare Git mirror per repository
          - `artifacts/<mirror_id>/<commit>.tar`: immutable tracked-tree bytes
          - `identities/<mirror_id>/<commit>.json`: published artifact identity
          - `locks/<mirror_id>.lock`: cross-process publication lock

          Must be writable by the Crystal Forge server process. Only relevant
          when `source_delivery_mode = "server_bundled_archive"`.
        '';
      };

      source_mirror_root = lib.mkOption {
        type = lib.types.path;
        default = "/var/lib/crystal-forge/flake-mirrors";
        description = lib.mdDoc ''
          Root directory containing local bare Git mirrors used by verified
          source re-evaluation builds. Colocated server/builder deployments may
          share this root to avoid duplicate clones.
        '';
      };

      source_worktree_root = lib.mkOption {
        type = lib.types.path;
        default = "/var/lib/crystal-forge/flake-worktrees";
        description = lib.mdDoc ''
          Root directory containing detached Git worktrees checked out at exact
          authorized commit SHAs for verified source re-evaluation builds.
        '';
      };

      cleanup_source_worktrees = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Remove detached source worktrees under `source_worktree_root` after a
          build and its reporting/cache-push lifecycle complete.
        '';
      };

      allow_import_from_derivation = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Allow builder-side verified source re-evaluation to run Nix
          import-from-derivation (IFD) during `nix eval`.

          Evaluator contract version 1 requires this value to be `true` on both
          the authoritative server and builder. Disable verified-source support
          before setting this option to `false`.
        '';
      };

      cve_scanning_enabled = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Advertise structured CVE scan support from the existing Crystal Forge
          builder service.

          The option defaults to `true` when `build.enable` starts the builder.
          Set it to `false` to keep build execution enabled while making the
          builder ineligible for CVE scan leases. Scans use one fixed concurrent
          slot. A post-build scan and cache push can run concurrently, but the
          builder does not claim another build until both outcomes settle. Scan
          failure does not change a successful build outcome.

          This option does not create a second service. The existing builder
          service keeps `vulnix` in its `PATH`.
        '';
      };
    };

    vulnix = {
      timeout = lib.mkOption {
        type = lib.types.str;
        default = "5m";
        description = "Timeout for vulnix scans";
      };
      max_retries = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 5;
        description = "Max retries";
      };
      enable_whitelist = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable whitelist";
      };
      extra_args = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [];
        description = "Extra args";
      };
      whitelist_path = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Whitelist path";
      };
      poll_interval = lib.mkOption {
        type = lib.types.str;
        default = "1m";
        description = "Polling interval for CVE jobs";
      };
    };

    cache = {
      cache_type = lib.mkOption {
        type = lib.types.enum ["S3" "Attic" "Http" "Nix"];
        default = "Nix";
        description = "Type of cache to use";
      };
      push_to = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Cache URI to push to";
      };
      push_after_build = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Push after build";
      };
      signing_key = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Signing key path";
      };
      compression = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Compression method";
      };
      push_filter = lib.mkOption {
        type = lib.types.nullOr (lib.types.listOf lib.types.str);
        default = null;
        description = "Push filter";
      };
      parallel_uploads = lib.mkOption {
        type = lib.types.ints.positive;
        default = 4;
        description = "Parallel uploads";
      };
      # S3-specific options
      s3_region = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "S3 region for cache";
      };
      s3_profile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "AWS profile to use for S3 cache";
      };
      encryption_key_file = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "Path to file containing CRYSTAL_FORGE_CACHE_ENCRYPTION_KEY for encrypting cache credentials at rest";
      };
      # Attic-specific options
      attic_token = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Attic authentication token";
      };
      attic_cache_name = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Attic cache name";
      };
      attic_ignore_upstream_cache_filter = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Push full derivation to attic";
      };
      attic_jobs = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 5;
        description = "Parallel Attic cache uploads";
      };
      # Retry configuration
      max_retries = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 3;
        description = "Maximum retry attempts for cache operations";
      };
      retry_delay_seconds = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 5;
        description = "Delay between retry attempts in seconds";
      };
      poll_interval = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 5;
        description = "Delay between cache push attempts in seconds";
      };
      force_repush = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Force re-push to cache even if it thinks it's already there.";
      };
    };
    deployment = {
      max_deployment_age_minutes = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 30;
        description = "Maximum age in minutes for deployments to be considered valid";
      };
      dry_run_first = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Perform a dry run before actual deployment";
      };
      fallback_to_local_build = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Fallback to local build if remote build fails";
      };
      deployment_timeout_minutes = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 60;
        description = "Timeout for deployment operations in minutes";
      };
      cache_url = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Cache URL for deployment artifacts";
      };
      cache_public_key = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Cache Public Key for deployment artifacts";
      };
      deployment_poll_interval = lib.mkOption {
        type = lib.types.str;
        default = "15m";
        description = lib.mdDoc ''
          Interval between deployment polling checks, as a human duration such
          as "15m" or "1h 30m". The duration must resolve to nonnegative whole
          seconds. The agent also accepts integer seconds in TOML for deployed
          configuration compatibility and serializes this interval as integer
          seconds. Invalid, overflowing, and fractional-second values are rejected.
        '';
      };
      post_agent_start_deployment_delay = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 60;
        description = lib.mdDoc ''
          Seconds after the Crystal Forge agent process starts before it may
          execute a server-requested deployment. This gives freshly started or
          restarted agents time to settle before running switch-to-configuration.
        '';
      };
      require_sigs = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Check sigs before deployment";
      };
      deployment_strategy = lib.mkOption {
        type = lib.types.enum ["immediate_persist" "boot_only"];
        default = "immediate_persist";
        description = lib.mdDoc ''
          Deployment strategy for agent deployments.

          **immediate_persist** (default): Creates a NixOS generation and activates
          it immediately. The deployment persists across reboots and appears in the
          bootloader menu.

          **boot_only**: Creates a NixOS generation but only activates it on the
          next boot. The current running system remains unchanged until reboot.

          Both strategies create proper NixOS generations to ensure deployments
          persist across reboots.
        '';
      };
    };
    systems = lib.mkOption {
      type = lib.types.listOf (lib.types.submodule {
        options = {
          hostname = lib.mkOption {
            type = lib.types.str;
            description = "System hostname";
          };
          public_key = lib.mkOption {
            type = lib.types.str;
            description = "Base64-encoded Ed25519 public key";
          };
          environment = lib.mkOption {
            type = lib.types.str;
            description = "Environment name";
          };
          flake_name = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "Flake ref name";
          };
          desired_target = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "Desired derivation hash for system";
          };
          deployment_policy = lib.mkOption {
            type = lib.types.enum ["manual" "auto_latest" "pinned"];
            default = "manual";
            description = "Deployment policy for the system";
          };
        };
      });
      default = [];
      description = "Systems to register with Crystal Forge";
      example = [
        {
          hostname = "myhost";
          public_key = "base64encodedkey";
          environment = "production";
          flake_name = "dotfiles";
          desired_target = null;
          deployment_policy = "manual";
        }
      ];
    };

    environments = lib.mkOption {
      type = lib.types.listOf (lib.types.submodule {
        options = {
          name = lib.mkOption {
            type = lib.types.str;
            description = "Environment name";
          };
          description = lib.mkOption {
            type = lib.types.str;
            description = "Description";
          };
          is_active = lib.mkOption {
            type = lib.types.bool;
            description = "Active flag";
          };
          risk_profile = lib.mkOption {
            type = lib.types.str;
            description = "Risk profile";
          };
          compliance_level = lib.mkOption {
            type = lib.types.str;
            description = "Compliance level";
          };
        };
      });
      default = [];
      description = "List of environments";
      example = [
        {
          name = "dev";
          description = "Development environment for Crystal Forge agents and evaluation";
          is_active = true;
          risk_profile = "LOW";
          compliance_level = "NONE";
        }
      ];
    };

    hardening = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Run the durable hardening scan worker separately from the API server.
          Automatic enqueueing remains controlled by
          `server.auto_hardening_scans` and defaults to disabled.
        '';
      };

      systemd_memory_high = lib.mkOption {
        type = lib.types.str;
        default = "8G";
        description = "MemoryHigh for the isolated hardening worker slice.";
      };

      systemd_memory_max = lib.mkOption {
        type = lib.types.str;
        default = "12G";
        description = "MemoryMax for the isolated hardening worker slice.";
      };

      systemd_memory_swap_max = lib.mkOption {
        type = lib.types.str;
        default = "512M";
        description = "MemorySwapMax for the isolated hardening worker slice.";
      };

      systemd_cpu_quota = lib.mkOption {
        type = lib.types.int;
        default = 200;
        description = "CPU quota percentage for the hardening worker slice.";
      };

      systemd_tasks_max = lib.mkOption {
        type = lib.types.int;
        default = 512;
        description = "Maximum tasks in the hardening worker cgroup.";
      };
    };

    server = {
      enable = lib.mkEnableOption "Crystal Forge Server";
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.crystal-forge.default.cf-server-drv;
        defaultText = lib.literalExpression "pkgs.crystal-forge.default.cf-server-drv";
        description = lib.mdDoc ''
          Package providing the `server`, `hardening-worker`, and
          `config-inspector-worker` binaries.

          The default is the production server, which embeds the web UI and
          therefore depends on the web UI build.

          Set this to `pkgs.crystal-forge.default.cf-server-core-drv` for a
          deployment or test that does not serve the browser UI. The core
          build has no web UI input, so a web UI change does not rebuild it.
          A core build answers a UI route with 404 Not Found; API routes are
          unaffected.
        '';
      };
      host = lib.mkOption {
        type = lib.types.str;
        default = "0.0.0.0";
        description = ''
          Server bind address. The default listens on all IPv4 interfaces,
          preserving the effective default from before the server honored this
          option. Use 127.0.0.1 for a loopback-only API, for example behind a
          local reverse proxy. A wildcard listener can accept remote connections
          wherever existing network and firewall policy permits; this option
          does not open firewall ports.
        '';
      };
      port = lib.mkOption {
        type = lib.types.port;
        default = 3000;
        description = "Server port";
      };
      auth_mode = lib.mkOption {
        type = lib.types.enum ["local" "oidc"];
        default = "local";
        description = lib.mdDoc ''
          This is the type of authentication mode to use.

          - `local` — use users created and stored locally
          - `oidc`  — use a supported OIDC provider
        '';
      };
      oidc = {
        issuerUrl = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://keycloak.example.com/realms/crystal-forge";
          description = lib.mdDoc ''
            OIDC issuer URL.

            Required when `services.crystal-forge.server.auth_mode = "oidc"`.
          '';
        };

        clientId = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "crystal-forge-server";
          description = lib.mdDoc ''
            OIDC client ID.

            Required when `services.crystal-forge.server.auth_mode = "oidc"`.
          '';
        };

        clientSecret = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = lib.mdDoc ''
            OIDC client secret as a literal value.

            Prefer `clientSecretFile` so the secret is not embedded in the Nix store.
            This option is intended for local development and tests.
          '';
        };

        clientSecretFile = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          description = lib.mdDoc ''
            Path to a file containing the OIDC client secret.

            This is the recommended way to provide secrets.
          '';
        };

        redirectUri = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://forge.example.com/api/auth/oidc/callback";
          description = lib.mdDoc ''
            OIDC redirect URI registered with the provider.

            Required when `services.crystal-forge.server.auth_mode = "oidc"`.
          '';
        };

        scopes = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = ["openid" "profile" "email"];
          description = lib.mdDoc ''
            OIDC scopes requested during login.
          '';
        };

        entitlementMaxAgeSeconds = lib.mkOption {
          type = lib.types.ints.between 1 4294967295;
          default = 86400;
          description = lib.mdDoc ''
            Maximum age in seconds of a successful authoritative OIDC entitlement
            sync for OIDC-owned PAT eligibility. Stale, missing, invalid or
            unresolved entitlement evidence denies eligibility. Sign-in refreshes
            managed entitlements; this setting does not change browser session expiry.
          '';
        };

        emailClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for user email.";
        };

        nameClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for full name.";
        };

        givenNameClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for given name.";
        };

        familyNameClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for family name.";
        };

        rolesClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for roles/groups.";
        };

        preferredUsernameClaim = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional claim name for preferred username.";
        };

        bootstrapAdminGroup = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "crystal-forge-admins";
          description = lib.mdDoc ''
            OIDC group name that should automatically receive Admin role.

            This creates a bootstrap mapping on server startup, allowing initial
            admin access without manual database configuration. The group name
            will be normalized (trimmed and lowercased) to match the OIDC login
            flow.

            Idempotent: if the mapping already exists, it won't be recreated.

            After the first admin logs in, additional group-to-role mappings can
            be configured via the admin UI (when available) or by manually
            inserting into the `oidc_group_mappings` table.
          '';
        };
      };
      eval_workers = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 2;
        description = lib.mdDoc ''
          Number of worker threads for nix-eval-jobs parallel evaluation.
          Set to 0 for Crystal Forge to resolve Rust available_parallelism
          explicitly before starting nix-eval-jobs.

          This controls how many systems can be evaluated concurrently
          when processing flake commits.
        '';
      };

      eval_max_memory_mb = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = lib.mdDoc ''
          Per-worker memory threshold in MiB (despite the historical _mb name).
          An explicit value is passed unchanged, including 12288. Null omits
          the TOML field and selects Crystal Forge's automatic budget.

          Automatic sizing uses the minimum of physical memory and independently
          detected finite memory.high and memory.max across visible cgroup
          ancestors, not fluctuating MemAvailable. memory.high is a reclaim and
          throttling boundary, not an OOM-kill limit. Numeric zero is finite.
          It divides
          min(floor(effective MiB * eval_memory_max_percent / 100),
          effective MiB - eval_memory_reserve_mb) by the resolved worker count.
          Insufficient headroom is an error rather than a silent fallback.

          The pinned nix-eval-jobs 2.34.3 checks each worker's RSS after a job
          and restarts an oversized worker. A job can exceed this threshold;
          it is not a hard memory limit. Later nix-eval-jobs versions use a
          distinct aggregate workers * max-memory-size scheduler budget.
          Service-cgroup limits provide hard containment independently.
        '';
      };

      eval_memory_reserve_mb = lib.mkOption {
        type = lib.types.ints.positive;
        default = 4096;
        description = lib.mdDoc ''
          Headroom reserved in MiB from stable effective memory for automatic
          evaluator sizing. The reserve must be positive and leave room for
          the resolved workers. An explicit eval_max_memory_mb bypasses sizing.
        '';
      };

      eval_memory_max_percent = lib.mkOption {
        type = lib.types.ints.between 1 100;
        default = 85;
        description = lib.mdDoc ''
          Maximum percentage of stable effective memory for automatic evaluator
          sizing, from 1 through 100 inclusive. Crystal Forge uses the smaller
          of the floored percentage budget and the reserve-subtracted budget,
          then divides by the resolved worker count.
        '';
      };

      eval_output_idle_timeout_secs = lib.mkOption {
        type = lib.types.ints.positive;
        default = 900;
        description = lib.mdDoc ''
          Maximum seconds without evaluator output before cancellation.
          Output resets this idle clock. The independent absolute deadline
          remains active even when the evaluator continues producing output.
        '';
      };

      eval_overall_timeout_secs = lib.mkOption {
        type = lib.types.ints.positive;
        default = 3600;
        description = lib.mdDoc ''
          Absolute evaluator deadline in seconds from process start.
          Output does not reset this clock. The output-idle deadline can
          cancel evaluation earlier and is configured independently.
        '';
      };

      eval_discovery_timeout_secs = lib.mkOption {
        type = lib.types.ints.between 1 1800;
        default = 300;
        description = lib.mdDoc ''
          Absolute configuration-discovery deadline in seconds, from 1 through
          1800 inclusive. The default allows cold locked-input downloads.
          This deadline is independent of realization and bulk evaluator
          deadlines. Output does not reset this clock.
        '';
      };

      eval_check_cache = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = lib.mdDoc ''
          Whether to check cache status during evaluation.

          When enabled, nix-eval-jobs will report which derivations are
          already built (in local store or binary cache) vs need building.

          Disable if cache checking is slow or causing issues.
        '';
      };

      # Automatic admission is now tied to successful NixOS builds, not to
      # commit evaluation, and admission is a single database insert that never
      # spawns a subprocess. The default stays false so upgrading a deployment
      # never changes its workload on its own.
      #
      # The historical reason for the false default was a production OOM on
      # 2026-07-28 under the old evaluation-time design: every finalized system
      # re-enqueued the entire commit's derivation set, and each inserted row
      # immediately spawned a full `nix eval` subprocess. Nine concurrent
      # hardening evaluators overlapped one bulk nix-eval-jobs run, driving the
      # server cgroup to 58.5 GiB / 1.9 GiB swap with 0 B available and the API
      # unresponsive.
      #
      # When false, the crystal-forge-hardening worker still runs and processes
      # scans queued through the manual API endpoint. Only automatic admission
      # and the bounded backfill are suppressed.
      auto_hardening_scans = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = lib.mdDoc ''
          Automatically admit a systemd hardening scan when an exact NixOS
          configuration finishes building successfully, and let the hardening
          worker run a small bounded backfill for already built configurations
          that have no hardening evidence.

          Admission is one idempotent database insert inside the build-success
          transaction. It never starts an evaluation. Failed builds, cancelled
          builds, non-NixOS derivations, and configurations that were evaluated
          but never built admit nothing.

          Disabled by default so that upgrading does not change the workload of
          a running deployment. Enabling it is recommended when you want
          continuous hardening evidence: scan volume tracks real builds, the
          single serial worker and the shared heavy-Nix lock keep hardening to
          one evaluation at a time, and the backfill is limited to a small fixed
          batch per cycle. The cost of enabling it is queue depth and scan
          latency, not concurrent memory use.

          Manual scan requests remain available when this option is disabled.
        '';
      };

      allow_private_cache_test_targets = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = lib.mdDoc ''
          Allow `/api/v1/caches/test-credentials` to test private, loopback,
          and other non-routable cache endpoints.

          Keep disabled unless you explicitly need to test internal Attic/cache
          hosts from the admin UI.
        '';
      };

      attic_metrics_endpoints = lib.mkOption {
        type = lib.types.listOf (lib.types.submodule {
          options = {
            destination_id = lib.mkOption {
              type = lib.types.int;
              description = "Explicit Crystal Forge Attic destination database ID.";
            };
            url = lib.mkOption {
              type = lib.types.str;
              description = "HTTPS inventory adapter base with optional path prefix; no userinfo, query or fragment.";
            };
            token_file = lib.mkOption {
              type = lib.types.str;
              description = "Absolute non-store runtime token file owned by the server user, with no group/other permissions and no symlink.";
            };
          };
        });
        default = [];
        example = [{
          destination_id = 42;
          url = "https://metrics.example/prefix/";
          token_file = "/run/credentials/crystal-forge/attic-metrics";
        }];
        description = lib.mdDoc ''
          Explicit destination-ID bindings for Admin-only Attic inventory
          observations. Empty by default, so Attic totals remain unsupported.
          Uses a separate adapter token, never an Attic upload credential.
          Duplicate IDs or invalid entries fail closed on metrics requests.
          HTTPS targets use the existing cache-test private-target policy.
        '';
      };

      trust_forwarded_builder_https = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = lib.mdDoc ''
          Permit forwarded HTTPS verification for builder cache-push secrets
          and private agent cache-read credentials. Verification requires the
          actual direct socket peer to match `trustedProxyCidrs` and exactly
          one `X-Forwarded-Proto` header with the value `https`. `Forwarded`
          and protocol lists do not establish verified HTTPS.

          When `false` (the default), forwarded headers cannot authorize secret
          delivery. Builder requests that require secrets return
          a transient `dispatch:cache_config` failure and HTTP 404 (no work for
          that poll); unverified private agent delivery is withheld.

          Enable only behind a controlled HTTPS-terminating proxy that strips
          incoming `X-Forwarded-Proto` and sets one value itself. An enabled
          server requires an explicit nonempty `trustedProxyCidrs` list.
          Allow only narrow CIDRs for the proxy's direct backend socket peer,
          not builder or client addresses. Same-host loopback connections can
          use `127.0.0.1/32` and `::1/128`; remote proxies require their actual
          peer IP as `/32` or `/128`. No proxy CIDRs are added automatically.
        '';
      };

      notificationEmail = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = lib.mdDoc ''
            Enable outbound account notification email. This only enables the
            server-side delivery path when the endpoint, sender address, and
            external delivery policy also permit email. Disabled by default to
            avoid unsolicited email from new deployments.
          '';
        };

        externalDeliveryAllowed = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = lib.mdDoc ''
            Permit notification email to leave the deployment boundary. Keep
            this disabled for classified or otherwise restricted deployments.
          '';
        };

        endpoint = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://mail-provider.internal.example/send-crystal-forge-email";
          description = lib.mdDoc ''
            HTTP provider endpoint for notification email. Crystal Forge sends
            an authenticated-session-independent JSON POST containing the
            rendered text and HTML bodies and an `Idempotency-Key` header.
          '';
        };

        publicBaseUrl = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://crystal-forge.example.com";
          description = lib.mdDoc ''
            Canonical public Crystal Forge origin used to expand application
            routes in notification email. Must be an HTTPS origin without path,
            query, or fragment when notification email is enabled.
          '';
        };

        allowInsecureLoopback = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = lib.mdDoc ''
            Development-only escape hatch allowing an `http://` email provider
            endpoint when the endpoint host is loopback. Non-loopback provider
            endpoints must use HTTPS.
          '';
        };

        providerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/run/secrets/crystal-forge-email-provider-token";
          description = lib.mdDoc ''
            Runtime file containing the email provider bearer token. Do not use
            a Nix store path; provision this through a secret manager such as
            age/sops and point the option at the runtime secret file.
          '';
        };

        senderAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "crystal-forge@example.com";
          description = "Sender email address for account notifications.";
        };

        senderName = lib.mkOption {
          type = lib.types.str;
          default = "Crystal Forge";
          description = "Sender display name for account notifications.";
        };

        workerIntervalSeconds = lib.mkOption {
          type = lib.types.ints.positive;
          default = 60;
          description = "Polling interval for the immediate email delivery worker.";
        };

        maxAttempts = lib.mkOption {
          type = lib.types.ints.positive;
          default = 5;
          description = "Maximum notification email send attempts before terminal failure.";
        };

        requestTimeoutSeconds = lib.mkOption {
          type = lib.types.ints.positive;
          default = 30;
          description = "HTTP provider request timeout for notification email delivery.";
        };

        digestSchedule = lib.mkOption {
          type = lib.types.enum ["weekly_utc"];
          default = "weekly_utc";
          description = "Digest schedule. weekly_utc sends only the previous completed UTC week.";
        };
      };

      sessionLastSeenThrottleSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 300;
        description = "Minimum interval between writes to user session last-seen timestamps.";
      };

      sessionRetentionDays = lib.mkOption {
        type = lib.types.ints.positive;
        default = 30;
        description = "Retention period for expired or revoked account session records.";
      };

      accessTokens = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = lib.mdDoc ''
            Allow signed-in users to create, rotate and revoke their own access
            tokens. Tokens stay inert until a consumer such as MCP admits them.
            When false, create and rotate are rejected and existing tokens are
            not admitted; the policy endpoint, list, detail and revoking
            existing tokens still work.
          '';
        };

        defaultLifetimeDays = lib.mkOption {
          type = lib.types.ints.between 1 90;
          default = 30;
          description = lib.mdDoc ''
            Lifetime in days preselected when creating an access token. Must not
            exceed `maxLifetimeDays`.
          '';
        };

        maxLifetimeDays = lib.mkOption {
          type = lib.types.ints.between 1 90;
          default = 90;
          description = lib.mdDoc ''
            Maximum lifetime in days of any access token. 90 is the ceiling set
            by the access-token specification.
          '';
        };
      };

      mcp = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = lib.mdDoc ''
            Serve the read-only MCP endpoint at `POST /mcp`. Agents
            authenticate with a static `Authorization: Bearer cfat_v1_...`
            access token. Requires `accessTokens.enable`. When false, `/mcp`
            returns 404 and the access-token policy reports MCP as disabled.
          '';
        };

        publicUrl = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://crystal-forge.example.com/mcp";
          description = lib.mdDoc ''
            Absolute public URL of the MCP endpoint, shown in the token reveal
            and the Admin Server tab. Must use `https://`, or `http://` only
            for `localhost`, `127.0.0.1` or `::1`. No query, fragment or
            userinfo. A request with an `Origin` header is accepted only when
            the header equals the origin of this URL; when the URL is unset,
            every request with an `Origin` header is rejected.
          '';
        };
      };

      trustedProxyCidrs = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [];
        description = lib.mdDoc ''
          Explicit CIDRs for trusted reverse proxies' direct socket peers.
          Active-session address recording uses `X-Forwarded-For` only when
          the direct peer matches; otherwise it records the direct peer.

          Builder secret delivery and private agent cache-read delivery also
          require a matching direct peer, `trust_forwarded_builder_https`, and
          exactly one `X-Forwarded-Proto: https` header. A nonempty list alone
          does not authorize secret delivery. Missing or unmatched peers fail
          closed. Use narrow proxy peer `/32` or `/128` CIDRs, not builder or
          client IPs or broad network ranges. Loopback examples apply only when
          the proxy connects to the backend over same-host loopback.
        '';
        example = ["127.0.0.1/32" "::1/128"];
      };

      role_mapping = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = {};
        example = {
          "Admins" = "admin";
          "Developers" = "user";
        };
        description = lib.mdDoc ''
          Mapping from OIDC group/role claim values to Crystal Forge roles.

          Keys are the group names from the identity provider (e.g., Authentik),
          values are the Crystal Forge role names (e.g., "admin", "user").

          Example: `{ "Admins" = "admin"; "Developers" = "user"; }`
        '';
      };

      systemd_memory_max = lib.mkOption {
        type = lib.types.nullOr (lib.types.either lib.types.int lib.types.str);
        default = "75%";
        example = "8G";
        description = lib.mdDoc ''
          Maximum memory limit for the server systemd unit (MemoryMax).
          Passed as a systemd `MemoryMax` value (e.g. `"8G"` for 8 gibibytes).
          Defaults to `"75%"` so the server and evaluator descendants cannot
          consume all host memory. Set to `null` only when another cgroup
          boundary provides an equivalent hard limit.
        '';
      };

      systemd_memory_high = lib.mkOption {
        type = lib.types.nullOr (lib.types.either lib.types.int lib.types.str);
        default = "60%";
        example = "6G";
        description = lib.mdDoc ''
          Memory throttling threshold (MemoryHigh).
          Once exceeded, the unit is aggressively reclaimed.
          Defaults to `"60%"` to begin reclaim before the hard limit.
        '';
      };

      systemd_memory_swap_max = lib.mkOption {
        type = lib.types.nullOr (lib.types.either lib.types.int lib.types.str);
        default = "2G";
        example = "4G";
        description = lib.mdDoc ''
          Maximum swap usage for the server systemd unit (MemorySwapMax).
          Defaults to `"2G"` so evaluator descendants cannot exhaust host swap.
          Set to `null` only when another cgroup boundary provides equivalent
          swap containment.
        '';
      };

      systemd_cpu_quota = lib.mkOption {
        type = lib.types.nullOr lib.types.int;
        default = null;
        example = 400;
        description = lib.mdDoc ''
          CPU quota percentage for the server systemd unit (CPUQuota).
          Example: `400` means up to 4 CPU cores.
          Default is `null` (no limit).
        '';
      };
    };

    client = {
      enable = lib.mkEnableOption "Crystal Forge Agent";
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.crystal-forge.default.cf-agent-drv;
        defaultText = lib.literalExpression "pkgs.crystal-forge.default.cf-agent-drv";
        description = lib.mdDoc ''
          Package providing the `agent` binary.
        '';
      };
      server_host = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Server hostname";
      };
      server_port = lib.mkOption {
        type = lib.types.port;
        default = 3000;
        description = "Server port";
      };
      private_key = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = lib.mdDoc ''
          Path to the agent's Ed25519 private key file (base64, outside the Nix store).

          If null, the agent setup generates `${generatedAgentKeyPath}` and
          `/var/lib/crystal-forge-agent/agent.pub` with `cf-keygen` on first start
          and prints the public key in the journal. Register that public key for
          this system in Crystal Forge. An existing key is never replaced. The agent
          also logs its public key at every start.
        '';
      };
    };
    env-file = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/crystal-forge/.config/crystal-forge-attic.env";
      description = "Path to env file";
    };
  };

  config = lib.mkIf cfg.enable {
    nix.settings = lib.mkIf (cfg.server.enable || cfg.build.enable || cfg.client.enable) {
      experimental-features = ["nix-command" "flakes"];
      allowed-users = ["root" "crystal-forge"];
      trusted-users = ["root" "crystal-forge"];

      # Add substituters based on cache configuration
      substituters =
        lib.mkIf (cfg.cache.push_to != null) [cfg.cache.push_to];
      trusted-public-keys =
        lib.mkIf (cfg.deployment.cache_public_key != null)
        [cfg.deployment.cache_public_key];
    };

    users.users.crystal-forge = lib.mkIf (cfg.server.enable || cfg.build.enable) {
      description = "Crystal Forge service user";
      isSystemUser = true;
      group = "crystal-forge";
      home = "/var/lib/crystal-forge";
      createHome = true;
      # extraGroups is optional for daemon-style nix; keep empty unless needed.
      # extraGroups = [ "nixbld" ];
    };

    users.groups.crystal-forge = {};

    # SECURITY: Manage only these named directories, never their descendants.
    # Credentials can have caller-managed ownership and restrictive modes,
    # including secret-manager symlinks. Recursive Z/chmod/chown would expose
    # private files and make OpenSSH reject otherwise valid cache identities.
    # The generated config and default generated keys have explicit file
    # lifecycles in makeConfigScript; caller-provided keys are not normalized.
    systemd.tmpfiles.rules = [
      "d /var/lib/crystal-forge 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.cache 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.cache/nix 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/tmp 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/builds 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/workdir 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.ssh 0700 crystal-forge crystal-forge -"
      "f /var/lib/crystal-forge/config.toml 0600 crystal-forge crystal-forge - -"
      "d /var/lib/crystal-forge/.config 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.config/attic 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.config/nix 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.local 0755 crystal-forge crystal-forge -"
      "d /var/lib/crystal-forge/.local/share 0755 crystal-forge crystal-forge -"
      "d /var/cache/crystal-forge/gc-roots 0755 crystal-forge crystal-forge -" # <-- ADD THIS
    ] ++ lib.optional cfg.server.enable
      "d ${toString cfg.build.source_archive_root} 0750 crystal-forge crystal-forge -";

    # Aggregate resource boundary that caps the combined memory of the API
    # server, the hardening worker, the Config Inspector worker, and all their
    # Nix subprocess descendants. crystal-forge-server.service attaches
    # directly. crystal-forge-hardening.service and
    # crystal-forge-config-inspector.service attach through nested slices.
    systemd.slices.crystal-forge = lib.mkIf cfg.server.enable {
      description = "Crystal Forge aggregate resource boundary";
      sliceConfig = {
        MemoryHigh = "85%";
        MemoryMax = "90%";
        MemorySwapMax = "2G";
        TasksMax = 4096;
      };
    };

    # ── Slice hierarchy note ─────────────────────────────────────────────────
    # systemd derives a slice's parent from its name by splitting on dashes,
    # so the LEFTMOST prefix segments determine ancestry:
    #
    #   crystal-forge-hardening.slice
    #       → parent: crystal-forge.slice   ✓
    #
    #   crystal-forge-config-inspector.slice
    #       → parent: crystal-forge-config.slice
    #       → ancestor: crystal-forge.slice ✓
    #
    #   hardening-crystal-forge.slice
    #       → parent: hardening.slice       ✗  (root level, NOT under crystal-forge)
    #
    # IMPORTANT: Each slice attribute name and its service Slice= assignment
    # MUST use the same "crystal-forge-*" name to achieve nesting under
    # crystal-forge.slice. Do not swap the words.
    systemd.slices.crystal-forge-hardening = lib.mkIf (cfg.server.enable && cfg.hardening.enable) {
      description = "Crystal Forge hardening worker resource boundary";
      sliceConfig = {
        MemoryHigh = cfg.hardening.systemd_memory_high;
        MemoryMax = cfg.hardening.systemd_memory_max;
        MemorySwapMax = cfg.hardening.systemd_memory_swap_max;
        CPUQuota = toString cfg.hardening.systemd_cpu_quota + "%";
        TasksMax = cfg.hardening.systemd_tasks_max;
      };
    };

    systemd.slices.crystal-forge-config-inspector = lib.mkIf cfg.server.enable {
      description = "Crystal Forge Config Inspector resource boundary";
      sliceConfig = {
        MemoryHigh = "8G";
        MemoryMax = "12G";
        MemorySwapMax = "512M";
        CPUQuota = "200%";
        TasksMax = 512;
      };
    };

    systemd.slices.crystal-forge-builds = lib.mkIf cfg.build.enable {
      description = "Crystal Forge Build Operations";
      sliceConfig = {
        # Use build config values or sensible defaults for the slice
        MemoryMax =
          lib.mkIf (cfg.build.systemd_memory_max != null)
          (cfg.build.systemd_memory_max + ""); # Ensure string conversion
        MemoryHigh = lib.mkIf (cfg.build.systemd_memory_max != null) (let
          # Calculate 75% of max memory for "high" threshold
          memStr = cfg.build.systemd_memory_max;
          memVal =
            if lib.hasSuffix "G" memStr
            then toString (lib.toInt (lib.removeSuffix "G" memStr) * 3 / 4) + "G"
            else if lib.hasSuffix "M" memStr
            then toString (lib.toInt (lib.removeSuffix "M" memStr) * 3 / 4) + "M"
            else memStr;
        in
          memVal);
        CPUQuota =
          lib.mkIf (cfg.build.systemd_cpu_quota != null)
          (toString cfg.build.systemd_cpu_quota + "%");
        TasksMax = "infinity"; # Keep this as a reasonable default
      };
    };

    services.postgresql = lib.mkIf cfg.local-database {
      # Enable PostgreSQL if server or dashboards need it
      enable = lib.mkIf (cfg.server.enable || cfg.dashboards.enable) true;

      # Ensure database exists (only needed for server)
      ensureDatabases = lib.mkIf cfg.server.enable [cfg.database.name];

      # Ensure users exist - combine both user types
      ensureUsers =
        lib.optional cfg.server.enable {
          name = cfg.database.user;
          ensureDBOwnership = true;
          ensureClauses.login = true;
        }
        ++ lib.optional cfg.dashboards.enable {
          name = cfg.dashboards.datasource.user;
          ensureDBOwnership = false;
        };

      # Identity map (only for server)
      identMap = lib.mkIf cfg.server.enable ''
        crystal-forge-map crystal-forge ${cfg.database.user}
      '';

      initialScript =
        lib.mkIf cfg.dashboards.enable
        (pkgs.writeText "init-crystal-forge-grafana.sql" ''
          -- Create users if they don't exist
          DO $$
          BEGIN
            IF NOT EXISTS (SELECT FROM pg_user WHERE usename = 'crystal_forge') THEN
              CREATE USER crystal_forge LOGIN;
            END IF;
            IF NOT EXISTS (SELECT FROM pg_user WHERE usename = 'grafana') THEN
              CREATE USER grafana LOGIN;
            END IF;
          END
          $$;

          -- Create database
          SELECT 'CREATE DATABASE crystal_forge OWNER crystal_forge'
          WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = 'crystal_forge')\gexec

          -- Grant database-level privileges
          GRANT ALL PRIVILEGES ON DATABASE crystal_forge TO crystal_forge;
          GRANT CONNECT ON DATABASE crystal_forge TO grafana;

          -- Connect to database and set schema permissions
          \c crystal_forge

          -- PostgreSQL 15+ requires explicit schema permissions
          ALTER SCHEMA public OWNER TO crystal_forge;

          -- Grant comprehensive permissions to grafana
          GRANT USAGE ON SCHEMA public TO grafana;
          GRANT CREATE ON SCHEMA public TO grafana;
          GRANT ALL PRIVILEGES ON SCHEMA public TO grafana;

          -- Grant permissions on all current tables and sequences
          GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO grafana;
          GRANT SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO grafana;

          -- Set default privileges for future objects created by crystal_forge
          ALTER DEFAULT PRIVILEGES FOR USER crystal_forge IN SCHEMA public
            GRANT SELECT ON TABLES TO grafana;

          -- Set default privileges for objects created by grafana
          ALTER DEFAULT PRIVILEGES FOR USER grafana IN SCHEMA public
            GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO grafana;
          ALTER DEFAULT PRIVILEGES FOR USER grafana IN SCHEMA public
            GRANT SELECT, UPDATE ON SEQUENCES TO grafana;
        '');

      # Authentication - combine rules for both users
      authentication = lib.mkAfter (lib.optionalString cfg.server.enable ''
          local  ${cfg.database.name}  ${cfg.database.user}  peer map=crystal-forge-map
          local  ${cfg.database.name}  ${cfg.database.user}  trust
          host   ${cfg.database.name}  ${cfg.database.user}  127.0.0.1/32  trust
          host   ${cfg.database.name}  ${cfg.database.user}  ::1/128       trust
        ''
        + lib.optionalString cfg.dashboards.enable ''
          local  ${cfg.database.name}  ${cfg.dashboards.datasource.user}  peer
          host   ${cfg.database.name}  ${cfg.dashboards.datasource.user}  127.0.0.1/32  trust
          host   ${cfg.database.name}  ${cfg.dashboards.datasource.user}  ::1/128       trust
        '');
    };

    # Grafana dashboard configuration
    services.grafana = lib.mkIf cfg.dashboards.enable {
      enable = true;
      settings = {
        "plugin.grafana-postgresql-datasource" = {enabled = true;};
        security = {
          # Use old default for test/dev environments
          # Production deployments should override this with a secure value
          secret_key = lib.mkDefault "SW2YcwTIb9zpOOhoPsMm";
        };
      };

      provision = lib.mkIf cfg.dashboards.grafana.provision {
        enable = true;

        datasources.settings = {
          apiVersion = 1;
          datasources = [
            ({
                uid = "crystal-forge-postgres";
                name = cfg.dashboards.datasource.name;
                type = "postgres";
                url = "${cfg.dashboards.datasource.host}:${
                  toString cfg.dashboards.datasource.port
                }";
                database = cfg.dashboards.datasource.database;
                user = cfg.dashboards.datasource.user;
                jsonData = {
                  sslmode = cfg.dashboards.datasource.sslMode;
                  postgresVersion = 1400;
                  timescaledb = false;
                };
                isDefault = false;
                editable = true;
              }
              // lib.optionalAttrs
              (cfg.dashboards.datasource.passwordFile != null) {
                secureJsonData = {
                  password = "$__file{${cfg.dashboards.datasource.passwordFile}}";
                };
              })
          ];
        };

        dashboards.settings = {
          apiVersion = 1;
          providers = [
            {
              name = "Crystal Forge";
              type = "file";
              options.path = "${pkgs.crystal-forge.dashboards}/dashboards";
              disableDeletion = cfg.dashboards.grafana.disableDeletion;
              updateIntervalSeconds = 60;
            }
          ];
        };
      };
    };

    systemd.services.crystal-forge-grafana-db-init = lib.mkIf cfg.dashboards.enable {
      description = "Initialize Crystal Forge database for Grafana";
      after = lib.optional cfg.local-database "postgresql.service";
      before = ["grafana.service"];
      wantedBy = ["multi-user.target"];

      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };

      environment = {
        PGHOST = cfg.dashboards.datasource.host;
        PGPORT = toString cfg.dashboards.datasource.port;
        PGDATABASE = cfg.dashboards.datasource.database;
        PGUSER =
          cfg.dashboards.datasource.user; # Use the main CF user to grant permissions
        AUTH_MODE = cfg.server.auth_mode;
      };

      script = let
        psqlCmd =
          if cfg.local-database
          then "${postgres_pkg}/bin/psql"
          else "${pkgs.postgresql}/bin/psql";
      in ''
        # Wait for database to be available
        max_attempts=30
        attempt=0
        while ! ${psqlCmd} -c "SELECT 1" >/dev/null 2>&1; do
          attempt=$((attempt + 1))
          if [ $attempt -ge $max_attempts ]; then
            echo "Failed to connect to database after $max_attempts attempts"
            exit 1
          fi
          echo "Waiting for database... (attempt $attempt/$max_attempts)"
          sleep 2
        done

        # Create grafana user if it doesn't exist (works for both local and remote)
        ${psqlCmd} <<'EOF'
        DO $$
        BEGIN
          IF NOT EXISTS (SELECT FROM pg_user WHERE usename = '${cfg.dashboards.datasource.user}') THEN
            CREATE USER ${cfg.dashboards.datasource.user} LOGIN;
          END IF;
        END
        $$;

        -- Grant permissions
        GRANT USAGE ON SCHEMA public TO ${cfg.dashboards.datasource.user};
        GRANT SELECT ON ALL TABLES IN SCHEMA public TO ${cfg.dashboards.datasource.user};
        GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO ${cfg.dashboards.datasource.user};

        -- Set default privileges
        ALTER DEFAULT PRIVILEGES FOR USER ${cfg.database.user} IN SCHEMA public
          GRANT SELECT ON TABLES TO ${cfg.dashboards.datasource.user};
        EOF
      '';
    };

    systemd.services.grafana = lib.mkIf cfg.dashboards.enable {
      after =
        lib.optionals cfg.local-database ["postgresql.service"]
        ++ ["crystal-forge-grafana-db-init.service"];
      wants = ["crystal-forge-grafana-db-init.service"];
      requires = ["crystal-forge-grafana-db-init.service"];
    };
    systemd.services."crystal-forge-postgres-jobs" = lib.mkIf cfg.server.enable {
      description = "Crystal Forge Postgres Jobs";
      after = ["postgresql.service"];
      wantedBy = ["multi-user.target"];

      serviceConfig = {
        Type = "oneshot";
        User = "crystal-forge";
        Group = "crystal-forge";
        StateDirectory = "crystal-forge";
        RuntimeDirectory = "crystal-forge";
        CacheDirectory = "crystal-forge-nix";
      };

      environment = {
        DB_HOST = cfg.database.host;
        DB_PORT = toString cfg.database.port;
        DB_NAME = cfg.database.name;
        DB_USER = cfg.database.user;
        DB_PASSWORD =
          lib.mkIf (cfg.database.passwordFile == null) cfg.database.password;
        JOB_DIR = "${pkgs.crystal-forge.run-postgres-jobs}/jobs";
        # disable registry and per-user nix.conf for deterministic evals
        NIX_REGISTRY = "/dev/null";
        NIX_CONFIG_DIR = "/dev/null";
      };

      script =
        lib.optionalString (cfg.database.passwordFile != null) ''
          export DB_PASSWORD="$(cat ${cfg.database.passwordFile})"
          exec ${pkgs.crystal-forge.run-postgres-jobs}/bin/run-postgres-jobs
        ''
        + lib.optionalString (cfg.database.passwordFile == null) ''
          exec ${pkgs.crystal-forge.run-postgres-jobs}/bin/run-postgres-jobs
        '';
    };

    systemd.timers."crystal-forge-postgres-jobs" = lib.mkIf cfg.server.enable {
      description = "Run Crystal Forge Postgres Jobs daily at midnight";
      wantedBy = ["timers.target"];
      timerConfig = {
        OnCalendar = "*-*-* 00:00:00";
        Persistent = true;
      };
    };

    security.polkit.enable = true;
    security.polkit.extraConfig = ''
      polkit.addRule(function(action, subject) {
        if (subject.user === "crystal-forge") {
          if (action.id === "org.freedesktop.systemd1.manage-units" ||
              action.id === "org.freedesktop.systemd1.set-property") {
            return polkit.Result.YES;
          }
        }
      });
    '';

    systemd.services.crystal-forge-builder = lib.mkIf cfg.build.enable (let
      # Parse cfg.build.systemd_properties (["Environment=FOO=bar" "IOWeight=100" …])
      parsed =
        lib.foldl' (acc: prop: let
          kv = lib.splitString "=" prop;
          key = lib.elemAt kv 0;
          val = lib.concatStringsSep "=" (lib.drop 1 kv);
        in
          if key == "Environment"
          then acc // {env = (acc.env or []) ++ [val];}
          else acc // {svc = (acc.svc or {}) // {${key} = val;};}) {
          env = [];
          svc = {};
        }
        cfg.build.systemd_properties;

      envFromProps = builtins.listToAttrs (map (s: let
        p = lib.splitString "=" s;
      in {
        name = lib.elemAt p 0;
        value = lib.concatStringsSep "=" (lib.drop 1 p);
      }) parsed.env);
    in {
      description = "Crystal Forge Builder";
      wantedBy = ["multi-user.target"];
      after =
        lib.optional
        (cfg.local-database && !cfg.build.api_mode)
        "postgresql.service";
      wants =
        lib.optional
        (cfg.local-database && !cfg.build.api_mode)
        "postgresql.service";

      path = with pkgs;
        [
          evaluatorNix
          pkgs.crystal-forge.default.niks3
          git
          gnutar
          gzip
          vulnix
          systemd
          nix-fast-build
          nix-eval-jobs
          # API builders may receive server-supplied Attic cache-push
          # credentials per job even when their local cfg.cache.cache_type is
          # not Attic. Keep the client in PATH so those pushes can run.
          attic-client
        ];

      # Merge existing env with any Environment=… pairs from systemd_properties
      environment = lib.mkMerge [
        {
          RUST_LOG = cfg.log_level;
          NIX_REMOTE = "daemon";
          # NIX_USER_CACHE_DIR = "/var/cache/crystal-forge-nix";
          TMPDIR = "/var/lib/crystal-forge/tmp";
          XDG_RUNTIME_DIR = "/run/crystal-forge";
          XDG_CONFIG_HOME = "/var/lib/crystal-forge/.config";
          HOME = "/var/lib/crystal-forge";
          # disable registry and per-user nix.conf for deterministic evals
          NIX_REGISTRY = "/dev/null";
          NIX_CONFIG_DIR = "/dev/null";
          GC_MARKERS = "1";
        }
        # Add required Builder API environment variables
        (lib.mkIf cfg.build.api_mode {
          CRYSTAL_FORGE__BUILDER__PRIVATE_KEY_PATH =
            if cfg.build.api_key_file != null
            then toString cfg.build.api_key_file
            else "/var/lib/crystal-forge/builder-api.key";
          CRYSTAL_FORGE__BUILDER__SERVER_URL = cfg.build.server_url;
          CRYSTAL_FORGE__BUILDER__CVE_SCANNING_ENABLED =
            lib.boolToString cfg.build.cve_scanning_enabled;
        })
        # Add Attic-specific environment variables if using Attic cache
        (lib.mkIf (cfg.cache.cache_type == "Attic") {
            # Force these to be available even if not in envFromProps
            ATTIC_SERVER_URL =
              envFromProps.ATTIC_SERVER_URL or "http://atticCache:8080";
            ATTIC_REMOTE_NAME = envFromProps.ATTIC_REMOTE_NAME or "local";
            # Only set ATTIC_TOKEN if it's provided
          }
          // lib.optionalAttrs (envFromProps ? ATTIC_TOKEN) {
            ATTIC_TOKEN = envFromProps.ATTIC_TOKEN;
          })
        envFromProps
      ];

      preStart = ''
        mkdir -p /run/crystal-forge
        ${configScriptBuilder}
        mkdir -p /var/lib/crystal-forge/.config/attic

        # tmpfiles owns directory setup. Preserve descendant credential modes
        # and ownership, including files managed by an external secret manager.

        # Source the attic environment if it exists
        if [ -f ${cfg.env-file} ]; then
          echo "Loading Attic environment variables from ${cfg.env-file}"
          set -a
          source ${cfg.env-file}
          set +a

          # Verify the environment was loaded
          echo "ATTIC_SERVER_URL: ''${ATTIC_SERVER_URL:-NOT_SET}"
          echo "ATTIC_REMOTE_NAME: ''${ATTIC_REMOTE_NAME:-NOT_SET}"
          echo "ATTIC_TOKEN: ''${ATTIC_TOKEN:+SET}"
        fi

        # Test attic configuration directly in the service context. The builder
        # service already runs as crystal-forge.
        echo "Testing Attic configuration..."
        attic login list || echo "Attic configuration test failed"
      '';

      # Splice arbitrary unit properties (e.g., IOWeight=100, TasksMax=3000) parsed above
      serviceConfig =
        ({
            Type = "exec";
            ExecStart = builderScript;
            User = "crystal-forge";
            Group = "crystal-forge";
            Slice = "crystal-forge-builds.slice";

            StateDirectory = "crystal-forge";
            StateDirectoryMode = "0750";
            RuntimeDirectory = "crystal-forge";
            RuntimeDirectoryMode = "0700";
            CacheDirectory = "crystal-forge-nix";
            CacheDirectoryMode = "0750";
            WorkingDirectory = "/var/lib/crystal-forge/workdir";

            # When this service stops, kill all children
            KillMode = "control-group";

            # Make sure we load the environment file
            EnvironmentFile = [
              "-${cfg.env-file}"
              "-/var/lib/crystal-forge/.config/crystal-forge-attic.env"
            ];

            NoNewPrivileges = true;
            ProtectSystem = "no";
            ProtectHome = false;
            PrivateTmp = true;
            ProtectKernelTunables = true;
            ProtectKernelModules = true;
            ProtectControlGroups = true;

            TasksMax = "infinity";
            LimitNPROC = "infinity";
            LimitNOFILE = 1048576;
            OOMPolicy = "continue";

            ReadWritePaths = [
              "/var/lib/crystal-forge"
              "/tmp"
              "/run/crystal-forge"
              "/var/cache/crystal-forge-nix"
              "/var/cache/crystal-forge"
              "/var/lib/crystal-forge/.cache"
              "/nix/var/nix/daemon-socket"
            ];
            ReadOnlyPaths = ["/etc/nix" "/etc/ssl/certs"];

            Restart = "always";
            RestartSec = 5;
          }
          // parsed.svc)
        // {
          # Ensure ExecStart is never removed by parsed.svc merge
          ExecStart = lib.mkForce builderScript;
        };
    });

    systemd.services.crystal-forge-hardening = lib.mkIf (cfg.server.enable && cfg.hardening.enable) {
      description = "Crystal Forge Hardening Worker";
      wantedBy = ["multi-user.target"];
      after = ["crystal-forge-server.service"] ++ lib.optional cfg.local-database "postgresql.service";
      wants = ["crystal-forge-server.service"] ++ lib.optional cfg.local-database "postgresql.service";
      startLimitIntervalSec = 300;
      startLimitBurst = 2;

      path = with pkgs; [nix git openssh coreutils];
      environment = {
        RUST_LOG = cfg.log_level;
        TZDIR = "${pkgs.tzdata}/share/zoneinfo";
        LOCALE_ARCHIVE = "${pkgs.glibcLocales}/lib/locale/locale-archive";
        NIX_REMOTE = "daemon";
        HOME = "/var/lib/crystal-forge";
        XDG_CONFIG_HOME = "/var/lib/crystal-forge/.config";
        NIX_REGISTRY = "/dev/null";
        NIX_CONFIG_DIR = "/dev/null";
        NIX_USER_CONF_FILES = "/dev/null";
        NIX_CONFIG = ''
          experimental-features = nix-command flakes
          flake-registry =
        '';
        GIT_SSH_COMMAND = "ssh -i /var/lib/crystal-forge/.ssh/id_ed25519 -o UserKnownHostsFile=/var/lib/crystal-forge/.ssh/known_hosts -o StrictHostKeyChecking=yes";
        NIX_USER_CACHE_DIR = "/var/cache/crystal-forge-nix";
      };

      preStart = ''
        mkdir -p /run/crystal-forge
        ${configScriptServer}
      '';
      serviceConfig = {
        Type = "exec";
        ExecStart = hardeningWorkerScript;
        User = "crystal-forge";
        Group = "crystal-forge";
        WorkingDirectory = "/var/lib/crystal-forge";
        # Must match the slice defined above.  "crystal-forge-hardening" nests
        # under crystal-forge.slice.  "hardening-crystal-forge" would instead
        # attach to the root-level hardening.slice — see slice hierarchy note.
        Slice = "crystal-forge-hardening.slice";
        EnvironmentFile = ["-${cfg.env-file}"];
        # Kill all Nix subprocess descendants when the service stops or OOMs,
        # not just the direct hardening-worker process.
        KillMode = "control-group";
        # If the kernel OOM-kills something in this cgroup, stop the whole
        # service rather than leaving a partially-alive worker.
        OOMPolicy = "stop";
        Restart = "on-failure";
        RestartSec = 30;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = ["/var/lib/crystal-forge" "/var/cache/crystal-forge-nix"];
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
      };
    };

    systemd.services.crystal-forge-config-inspector = lib.mkIf cfg.server.enable {
      description = "Crystal Forge Config Inspector Worker";
      wantedBy = ["multi-user.target"];
      after = ["crystal-forge-server.service"] ++ lib.optional cfg.local-database "postgresql.service";
      wants = ["crystal-forge-server.service"] ++ lib.optional cfg.local-database "postgresql.service";
      startLimitIntervalSec = 300;
      startLimitBurst = 2;

      path = with pkgs; [evaluatorNix nix-eval-jobs git openssh coreutils];
      environment = {
        RUST_LOG = cfg.log_level;
        TZDIR = "${pkgs.tzdata}/share/zoneinfo";
        LOCALE_ARCHIVE = "${pkgs.glibcLocales}/lib/locale/locale-archive";
        NIX_REMOTE = "daemon";
        HOME = "/var/lib/crystal-forge";
        XDG_CONFIG_HOME = "/var/lib/crystal-forge/.config";
        NIX_REGISTRY = "/dev/null";
        NIX_CONFIG_DIR = "/dev/null";
        NIX_USER_CONF_FILES = "/dev/null";
        NIX_CONFIG = ''
          experimental-features = nix-command flakes
          flake-registry =
        '';
        GIT_SSH_COMMAND = "ssh -i /var/lib/crystal-forge/.ssh/id_ed25519 -o UserKnownHostsFile=/var/lib/crystal-forge/.ssh/known_hosts -o StrictHostKeyChecking=yes";
        NIX_USER_CACHE_DIR = "/var/cache/crystal-forge-nix";
      };

      preStart = ''
        mkdir -p /run/crystal-forge
        ${configScriptServer}
      '';
      serviceConfig = {
        Type = "exec";
        ExecStart = configInspectorWorkerScript;
        User = "crystal-forge";
        Group = "crystal-forge";
        WorkingDirectory = "/var/lib/crystal-forge";
        # The dash hierarchy nests this slice under crystal-forge.slice.
        Slice = "crystal-forge-config-inspector.slice";
        EnvironmentFile = ["-${cfg.env-file}"];
        # Kill nix-eval-jobs and all descendants when the service stops or OOMs.
        KillMode = "control-group";
        # Stop the complete service if the kernel OOM-kills a cgroup process.
        OOMPolicy = "stop";
        Restart = "on-failure";
        RestartSec = 30;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = ["/var/lib/crystal-forge" "/var/cache/crystal-forge-nix"];
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
      };
    };

    systemd.services.crystal-forge-server = lib.mkIf cfg.server.enable {
      description = "Crystal Forge Server";
      wantedBy = ["multi-user.target"];
      after = lib.optional cfg.local-database "postgresql.service";
      wants = lib.optional cfg.local-database "postgresql.service";

      path = with pkgs; [
        evaluatorNix
        pkgs.crystal-forge.default.niks3
        git
        openssh
        nix-fast-build
        nix-eval-jobs
        vulnix
        coreutils
        findutils
        gnused
        gnugrep
        gnutar
        gzip
        # attic is used for cache push jobs that the server coordinates
        attic-client
        # systemd-run is used to scope nix-store builds and cache pushes
        systemd
      ];

      environment =
        {
          # Core runtime
          RUST_LOG = cfg.log_level;
          # Keep this in both supported modes: cf-config uses it when loading
          # `server.auth_mode`, and several auth route gates read it directly.
          AUTH_MODE = cfg.server.auth_mode;
          TZDIR = "${pkgs.tzdata}/share/zoneinfo";
          LOCALE_ARCHIVE = "${pkgs.glibcLocales}/lib/locale/locale-archive";

          # --- Critical Nix environment for deterministic evaluation ---
          # Use the daemon socket for evaluation
          NIX_REMOTE = "daemon";

          # Completely isolate from user registries/config
          HOME = "/var/lib/crystal-forge";
          XDG_CONFIG_HOME = "/var/lib/crystal-forge/.config";
          NIX_REGISTRY = "/dev/null";
          NIX_CONFIG_DIR = "/dev/null";
          NIX_USER_CONF_FILES = "/dev/null";

          # Enable flakes and nix-command — exactly as in your manual test
          NIX_CONFIG = ''
            experimental-features = nix-command flakes
            flake-registry =
          '';

          # Required to allow git+ssh or https fetches
          GIT_SSH_COMMAND = "ssh -i /var/lib/crystal-forge/.ssh/id_ed25519 -o UserKnownHostsFile=/var/lib/crystal-forge/.ssh/known_hosts -o StrictHostKeyChecking=yes";

          # Optional: specify cache location for nix-eval-jobs
          NIX_USER_CACHE_DIR = "/var/cache/crystal-forge-nix";
        }
        // lib.optionalAttrs (cfg.server.auth_mode == "oidc") ({
            CRYSTAL_FORGE_OIDC_ISSUER_URL = cfg.server.oidc.issuerUrl;
            CRYSTAL_FORGE_OIDC_CLIENT_ID = cfg.server.oidc.clientId;
            CRYSTAL_FORGE_OIDC_REDIRECT_URI = cfg.server.oidc.redirectUri;
            CRYSTAL_FORGE_OIDC_ENTITLEMENT_MAX_AGE_SECONDS =
              toString cfg.server.oidc.entitlementMaxAgeSeconds;
            CRYSTAL_FORGE_OIDC_SCOPES =
              lib.concatStringsSep "," cfg.server.oidc.scopes;
          }
          // lib.optionalAttrs (cfg.server.oidc.clientSecret != null) {
            CRYSTAL_FORGE_OIDC_CLIENT_SECRET = cfg.server.oidc.clientSecret;
          }
          // lib.optionalAttrs (cfg.server.oidc.emailClaim != null) {
            CRYSTAL_FORGE_OIDC_EMAIL_CLAIM = cfg.server.oidc.emailClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.nameClaim != null) {
            CRYSTAL_FORGE_OIDC_NAME_CLAIM = cfg.server.oidc.nameClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.givenNameClaim != null) {
            CRYSTAL_FORGE_OIDC_GIVEN_NAME_CLAIM = cfg.server.oidc.givenNameClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.familyNameClaim != null) {
            CRYSTAL_FORGE_OIDC_FAMILY_NAME_CLAIM = cfg.server.oidc.familyNameClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.rolesClaim != null) {
            CRYSTAL_FORGE_OIDC_ROLES_CLAIM = cfg.server.oidc.rolesClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.preferredUsernameClaim != null) {
            CRYSTAL_FORGE_OIDC_PREFERRED_USERNAME_CLAIM =
              cfg.server.oidc.preferredUsernameClaim;
          }
          // lib.optionalAttrs (cfg.server.oidc.bootstrapAdminGroup != null) {
            CRYSTAL_FORGE_OIDC_BOOTSTRAP_ADMIN_GROUP =
              cfg.server.oidc.bootstrapAdminGroup;
          });

      preStart = ''
        mkdir -p /run/crystal-forge
        ${configScriptServer}
        mkdir -p /var/lib/crystal-forge/.config/attic
        # tmpfiles owns directory setup; do not rewrite descendant credentials.
      '';

      serviceConfig = {
        Type = "exec";
        ExecStart = serverScript;
        User = "crystal-forge";
        Group = "crystal-forge";
        WorkingDirectory = "/var/lib/crystal-forge";
        # Place the API server in the aggregate crystal-forge.slice so its
        # memory and the memory of all Nix subprocess descendants count toward
        # the aggregate cap defined in systemd.slices.crystal-forge above.
        Slice = "crystal-forge.slice";

        EnvironmentFile = ["-${cfg.env-file}"];

        # Filesystem permissions
        StateDirectory = "crystal-forge";
        StateDirectoryMode = "0750";
        RuntimeDirectory = "crystal-forge";
        RuntimeDirectoryMode = "0700";
        CacheDirectory = "crystal-forge-nix";
        CacheDirectoryMode = "0750";

        # Read/write permissions
        ReadWritePaths = [
          "/var/lib/crystal-forge"
          (toString cfg.build.source_archive_root)
          "/var/lib/crystal-forge/.cache"
          "/tmp"
          "/run/crystal-forge"
          "/var/cache/crystal-forge"
          "/var/cache/crystal-forge-nix"
          "/nix/var/nix/daemon-socket"
        ];

        # Security isolation
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "no";
        ProtectHome = false;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;

        Restart = "always";
        RestartSec = 5;

        # Resource limits — nix-eval-jobs workers are memory-intensive and
        # the server must not exhaust the host under concurrent evaluation,
        # build preparation, and closure counting. Defaults use host-relative
        # memory limits plus a bounded swap allowance; deployments can override
        # them with absolute values. Example for a 16 GB desktop host:
        #   systemd_memory_high = "6G";
        #   systemd_memory_max = "8G";
        #   systemd_cpu_quota = 400;
        MemoryHigh = lib.mkIf (cfg.server.systemd_memory_high != null)
          (toString cfg.server.systemd_memory_high);
        MemoryMax = lib.mkIf (cfg.server.systemd_memory_max != null)
          (toString cfg.server.systemd_memory_max);
        MemorySwapMax = lib.mkIf (cfg.server.systemd_memory_swap_max != null)
          (toString cfg.server.systemd_memory_swap_max);
        CPUQuota = lib.mkIf (cfg.server.systemd_cpu_quota != null)
          "${toString cfg.server.systemd_cpu_quota}%";

        # Kill the entire control group (including descendant nix-eval-jobs
        # workers) when the service stops or restarts, preventing orphaned
        # evaluator processes from accumulating.
        KillMode = "control-group";
        OOMPolicy = "stop";
      };
    };

    systemd.services.crystal-forge-agent = lib.mkIf cfg.client.enable {
      description = "Crystal Forge Agent";
      wantedBy = ["multi-user.target"];
      after = lib.optional cfg.server.enable "crystal-forge-server.service";

      path = with pkgs; [
        evaluatorNix
        nix-eval-jobs
        nix-fast-build
        coreutils
        zfs
        util-linux
        iproute2
        nettools
        pciutils
        usbutils
        dmidecode
        procps
        parted
        systemd
        gawk
        gnused
        gnugrep
        findutils
        vulnix
        nixos-rebuild
        git
      ];
      environment = {
        RUST_LOG = cfg.log_level;
        # CRYSTAL_FORGE__CLIENT__SERVER_HOST = cfg.client.server_host;
        # CRYSTAL_FORGE__CLIENT__SERVER_PORT = toString cfg.client.server_port;
        # CRYSTAL_FORGE__CLIENT__PRIVATE_KEY = cfg.client.private_key;

        # make nix/git caches writable for the agent
        HOME = "/var/lib/crystal-forge-agent";
        XDG_CACHE_HOME = "/var/lib/crystal-forge-agent/.cache";
        NIX_USER_CACHE_DIR = "/var/cache/crystal-forge-agent";

        NIX_CONFIG = ''
          experimental-features = nix-command flakes
          ${lib.optionalString (cfg.deployment.cache_url != null) ''
            substituters = ${cfg.deployment.cache_url}
          ''}
          ${lib.optionalString (cfg.deployment.cache_public_key != null) ''
            trusted-public-keys = ${cfg.deployment.cache_public_key}
          ''}
        '';
      };
      preStart = ''
        mkdir -p /var/lib/crystal-forge-agent
        ${configScriptAgent}
        ${lib.optionalString (cfg.client.private_key == null) ''
          if [ ! -f "${generatedAgentKeyPath}" ]; then
            # cf-keygen writes agent.key and agent.pub; umask keeps the private key 0600.
            (umask 077 && ${pkgs.crystal-forge.default.cf-keygen-drv}/bin/cf-keygen -y -f "${generatedAgentKeyPath}")
            chmod 644 /var/lib/crystal-forge-agent/agent.pub
            echo "SYSTEM REGISTRATION REQUIRED: register this agent public key for this system in Crystal Forge:"
            cat /var/lib/crystal-forge-agent/agent.pub
          fi
          chmod 600 "${generatedAgentKeyPath}"
        ''}
      '';

      serviceConfig = {
        Type = "exec";
        ExecStart = agentScript;
        User = "root";
        Group = "root";

        # Keep state + runtime under /var/lib and /run
        StateDirectory = "crystal-forge-agent";
        StateDirectoryMode = "0750";
        RuntimeDirectory = "crystal-forge-agent";
        RuntimeDirectoryMode = "0700";
        WorkingDirectory = "/var/lib/crystal-forge-agent";

        CacheDirectory = "crystal-forge-agent";

        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = false;

        # Allow writes where we actually need them
        ReadWritePaths = [
          "/nix/var/nix/profiles"
          "/nix/var/nix/gcroots"
          # "/boot"
          "/var/lib/crystal-forge-agent"
          "/var/cache/crystal-forge-agent"
          "/tmp"
          "/run/crystal-forge-agent"
        ];
        # Also ensure read-only access to CA bundle (good practice):
        ReadOnlyPaths = ["/etc/ssl/certs"];
        PrivateTmp = true;
        Restart = "always";
        RestartSec = 5;
      };
    };

    assertions = [
      {
        # SECURITY: This list identifies the proxy's direct backend peer.
        # The enclosing cfg.enable gate and server.enable scope exclude
        # inactive servers; runtime verification still checks the actual peer.
        assertion =
          (cfg.server.enable && cfg.server.trust_forwarded_builder_https)
          -> cfg.server.trustedProxyCidrs != [];
        message = "services.crystal-forge.server.trust_forwarded_builder_https requires nonempty services.crystal-forge.server.trustedProxyCidrs when services.crystal-forge.enable and services.crystal-forge.server.enable are true. Set narrow CIDRs for the reverse proxy's direct backend socket peer (Traefik peer IP /32 or /128), not builder/client IPs; no automatic or broad CIDR fallback is provided.";
      }
      {
        assertion =
          cfg.server.accessTokens.defaultLifetimeDays
          <= cfg.server.accessTokens.maxLifetimeDays;
        message = "services.crystal-forge.server.accessTokens.defaultLifetimeDays must not exceed maxLifetimeDays";
      }
      {
        assertion = cfg.server.mcp.enable -> cfg.server.accessTokens.enable;
        message = "services.crystal-forge.server.mcp.enable requires services.crystal-forge.server.accessTokens.enable, because MCP authenticates only with access tokens";
      }
      {
        assertion = !cfg.build.enable || cfg.build.api_mode;
        message = ''
          Crystal Forge builders now require API mode.

          Legacy direct-database builder mode has been removed. Set:

            services.crystal-forge.build.api_mode = true;

          The module will generate `/var/lib/crystal-forge/builder-api.key`
          on first start unless `services.crystal-forge.build.api_key_file` is
          set. Register the generated public key in the Crystal Forge UI.
        '';
      }
      {
        assertion =
          !(lib.elem "source_re_evaluate_verified" cfg.build.supported_execution_strategies)
          || cfg.build.allow_import_from_derivation;
        message = "Verified-source evaluator contract version 1 requires allow_import_from_derivation = true";
      }
      {
        assertion =
          !(cfg.server.enable && cfg.build.enable)
          || lib.elem cfg.build.remote_execution_strategy cfg.build.supported_execution_strategies;
        message = ''
          A colocated Crystal Forge builder must support the server's configured
          remote execution strategy. Add
          services.crystal-forge.build.remote_execution_strategy to
          services.crystal-forge.build.supported_execution_strategies.
        '';
      }
      {
        assertion =
          cfg.build.remote_execution_strategy != "source_re_evaluate_verified"
          || cfg.build.source_delivery_mode == "server_bundled_archive";
        message = "Verified-source evaluator contract version 1 requires source_delivery_mode = server_bundled_archive";
      }
      {
        assertion =
          cfg.server.enable
          || cfg.client.enable
          || cfg.build.enable
          || cfg.dashboards.enable;
        message = "At least one of server, client, build, or dashboards must be enabled";
      }
      {
        assertion =
          cfg.dashboards.enable
          -> (cfg.dashboards.datasource.host != null);
        message = "Crystal Forge dashboards require database.host or dashboards.datasource.host to be set";
      }
      {
        assertion =
          cfg.dashboards.enable
          && !cfg.local-database
          -> (cfg.dashboards.datasource.host != "/run/postgresql");
        message = "When using remote database for dashboards, dashboards.datasource.host must be a network address, not a socket path";
      }
      {
        assertion =
          cfg.server.auth_mode
          != "oidc"
          || (cfg.server.oidc.issuerUrl
            != null
            && cfg.server.oidc.clientId != null
            && cfg.server.oidc.redirectUri != null
            && ((cfg.server.oidc.clientSecret != null)
              || (cfg.server.oidc.clientSecretFile != null)));
        message = ''
          OIDC mode requires server.oidc.issuerUrl, server.oidc.clientId,
          server.oidc.redirectUri, and one of server.oidc.clientSecret or
          server.oidc.clientSecretFile.
        '';
      }
      {
        assertion =
          !(cfg.server.oidc.clientSecret
            != null
            && cfg.server.oidc.clientSecretFile != null);
        message = "Set only one of server.oidc.clientSecret and server.oidc.clientSecretFile";
      }
    ];
  };
}
