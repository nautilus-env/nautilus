async def install_test_extensions(db, *extensions: str) -> None:
    async with db.transaction() as tx:
        await tx.execute_raw("SELECT pg_advisory_xact_lock(781448032423398129)")
        for extension in extensions:
            await tx.execute_raw(f'CREATE EXTENSION IF NOT EXISTS "{extension}"')
