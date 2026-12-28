-- Attempts, retries and dispatches all read the immutable parent task.
ALTER TABLE tasks ADD COLUMN operation text NOT NULL DEFAULT 'build'
    CONSTRAINT tasks_operation_valid CHECK (operation IN ('build', 'test'));
