#!/usr/bin/env bash
# Starts the databases tests/compat/ecosystem-db.mjs runs against, in
# containers, with TLS certificates issued for this run by a throwaway test
# CA (made here with openssl, valid for 2 days, never committed):
#
#   tests/compat/ecosystem-db-services.sh CERT_DIR
#
#   PostgreSQL 17 (postgres:17-alpine)  127.0.0.1:${ECODB_PG_PORT:-15432}     TLS on (STARTTLS)
#   MySQL 8.4     (mysql:8.4)           127.0.0.1:${ECODB_MYSQL_PORT:-13306}  TLS on
#   MongoDB 7     (mongo:7)             127.0.0.1:${ECODB_MONGO_PORT:-27018}  no access control
#
# Containers are named ${ECODB_PREFIX:-ecodb}-{postgres,mysql,mongo}; the
# container CLI is ${ECODB_CLI:-docker}. User eco, password eco, database
# eco; MySQL root password root. CERT_DIR receives ca.pem (the CA the
# server certificates chain to), wrong-ca.pem (an unrelated CA, for the
# negative controls), server.pem and server.key (subjectAltName
# IP:127.0.0.1 and DNS:localhost). The servers copy the key into the
# container at start (owned by the database user, mode 0600), so a
# container restart keeps TLS.
set -euo pipefail

dir=${1:?usage: ecosystem-db-services.sh CERT_DIR}
cli=${ECODB_CLI:-docker}
prefix=${ECODB_PREFIX:-ecodb}
pg_port=${ECODB_PG_PORT:-15432}
mysql_port=${ECODB_MYSQL_PORT:-13306}
mongo_port=${ECODB_MONGO_PORT:-27018}
mount_opts=${ECODB_MOUNT_OPTS:-ro}

mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
(
  cd "$dir"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout ca.key -out ca.pem -days 2 \
    -subj "/CN=NextRS database test CA" -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign 2>/dev/null
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout server.key -out server.csr -subj "/CN=127.0.0.1" 2>/dev/null
  printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' > server.ext
  openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out server.pem -days 2 -extfile server.ext 2>/dev/null
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout wrong-ca.key -out wrong-ca.pem -days 2 -subj "/CN=Unrelated test CA" 2>/dev/null
  rm -f ca.key wrong-ca.key server.csr ca.srl
  openssl verify -CAfile ca.pem server.pem
)

"$cli" run -d --name "$prefix-postgres" -p "127.0.0.1:$pg_port:5432" \
  -e POSTGRES_USER=eco -e POSTGRES_PASSWORD=eco -e POSTGRES_DB=eco \
  -v "$dir:/certs:$mount_opts" --entrypoint sh postgres:17-alpine -c '
    install -o postgres -g postgres -m 0600 /certs/server.key /var/lib/postgresql/server.key &&
    install -o postgres -g postgres -m 0644 /certs/server.pem /var/lib/postgresql/server.pem &&
    exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/var/lib/postgresql/server.pem -c ssl_key_file=/var/lib/postgresql/server.key'

"$cli" run -d --name "$prefix-mysql" -p "127.0.0.1:$mysql_port:3306" \
  -e MYSQL_ROOT_PASSWORD=root -e MYSQL_USER=eco -e MYSQL_PASSWORD=eco -e MYSQL_DATABASE=eco \
  -v "$dir:/certs:$mount_opts" --entrypoint sh mysql:8.4 -c '
    mkdir -p /etc/mysql-tls &&
    install -o mysql -g mysql -m 0600 /certs/server.key /etc/mysql-tls/server.key &&
    install -o mysql -g mysql -m 0644 /certs/server.pem /etc/mysql-tls/server.pem &&
    install -o mysql -g mysql -m 0644 /certs/ca.pem /etc/mysql-tls/ca.pem &&
    exec docker-entrypoint.sh mysqld --ssl-ca=/etc/mysql-tls/ca.pem --ssl-cert=/etc/mysql-tls/server.pem --ssl-key=/etc/mysql-tls/server.key'

"$cli" run -d --name "$prefix-mongo" -p "127.0.0.1:$mongo_port:27017" mongo:7

# Ready when each answers over TCP (MySQL's entrypoint first runs a
# temporary server without networking).
wait_for() {
  local what=$1; shift
  for _ in $(seq 180); do
    if "$@" >/dev/null 2>&1; then echo "$what ready"; return 0; fi
    sleep 1
  done
  echo "$what did not start"; "$cli" logs "$prefix-$what" | tail -50; return 1
}
wait_for postgres "$cli" exec "$prefix-postgres" psql "postgresql://eco:eco@127.0.0.1:5432/eco?sslmode=require" -c "select 1"
wait_for mysql "$cli" exec "$prefix-mysql" mysql -h 127.0.0.1 -uroot -proot --ssl-mode=REQUIRED -e "select 1"
wait_for mongo "$cli" exec "$prefix-mongo" mongosh --quiet --eval "db.adminCommand({ ping: 1 })"
