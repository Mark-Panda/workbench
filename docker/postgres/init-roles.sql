-- 本地开发数据库角色初始化（首次启动空卷时由 PostgreSQL entrypoint 执行）
-- workbench_app 严禁拥有 SUPERUSER、CREATEDB、CREATEROLE 或 BYPASSRLS 权限。
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        CREATE ROLE workbench_app LOGIN PASSWORD 'dev_app_change_me'
            NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
    ELSE
        ALTER ROLE workbench_app WITH LOGIN PASSWORD 'dev_app_change_me'
            NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS;
    END IF;
END $$;

GRANT CONNECT ON DATABASE ai_workbench TO workbench_app;
GRANT USAGE ON SCHEMA public TO workbench_app;
