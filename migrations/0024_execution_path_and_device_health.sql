-- 执行路径（确定性 / LLM 自愈）与设备池健康字段（温度、电量、降温冷却截止时间）。

ALTER TABLE public.test_run_item_attempts
    ADD COLUMN IF NOT EXISTS execution_path TEXT NOT NULL DEFAULT 'deterministic';

ALTER TABLE public.devices
    ADD COLUMN IF NOT EXISTS temperature_celsius REAL,
    ADD COLUMN IF NOT EXISTS battery_percent INT,
    ADD COLUMN IF NOT EXISTS cooldown_until TIMESTAMPTZ;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'devices_battery_percent_range'
          AND conrelid = 'public.devices'::regclass
    ) THEN
        ALTER TABLE public.devices
            ADD CONSTRAINT devices_battery_percent_range
            CHECK (battery_percent IS NULL OR (battery_percent BETWEEN 0 AND 100));
    END IF;
END $$;
