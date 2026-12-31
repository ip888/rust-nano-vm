-- Disposable test schema only. V2 has no completed/cancelled state.
-- Simulate the caller's durable intake and terminal transaction alongside V2.
create table intake (
    id uuid primary key, token uuid unique not null, input_hash text not null,
    config_hash text not null, attempt bigint, worker text unique,
    outcome text check (outcome in ('completed','cancelled')), digest text,
    check ((outcome is not distinct from 'completed') = (digest is not null))
);

create function accept_item(i uuid, k uuid, h text, c text) returns uuid language plpgsql as $$
declare r intake;
begin
    insert into intake values (i,k,h,c) on conflict(token) do nothing;
    select * into strict r from intake where token=k for update;
    if (r.id,r.input_hash,r.config_hash) is distinct from (i,h,c) then
        raise exception 'intake conflict';
    end if;
    if r.outcome is null then
        return pipeline_job_enqueue(i,k,i,h,c,3);
    end if;
    return r.id;
end;
$$;

create function transition(i uuid, k uuid, h text, c text, f bigint, op text,
                           w text, d text) returns boolean language plpgsql as $$
declare r intake;
begin
    select * into r from intake where id=i and token=k and input_hash=h and config_hash=c
        and outcome is null for update;
    if not found then return false; end if;
    perform 1 from pipeline_job where id=i and idempotency_key=k and input_ref=i and
        input_sha256=h and config_sha256=c and fence=f and status='LEASED' for update;
    if not found or not exists(select 1 from pipeline_job where id=i
                               and lease_until > clock_timestamp()) then return false; end if;
    if op='current' then return r.attempt is null or r.attempt < f; end if;
    if op='started' and (r.attempt is null or r.attempt < f) and w is not null then
        update intake set attempt=f, worker=w where id=i;
        return true;
    end if;
    if op='completed' then
        if d is null or r.attempt is distinct from f or r.worker is distinct from w then
            return false;
        end if;
        if not pipeline_job_checkpoint(i,f,1,k,d) then return false; end if;
    elsif op is distinct from 'cancelled' or d is not null then
        return false;
    end if;
    update intake set outcome=op, digest=d, attempt=f,
        worker=case when attempt=f then worker end where id=i;
    delete from pipeline_job where id=i;
    return true;
end;
$$;
