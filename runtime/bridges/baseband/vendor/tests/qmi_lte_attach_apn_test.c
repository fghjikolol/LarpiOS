// SPDX-License-Identifier: MIT
// Exercise WDS Get LTE Attach Parameters, StartNetwork and StopNetwork against a deterministic QRTR transport.
#include <assert.h>
#include <errno.h>
#include <string.h>
#include "../qmi/qmi.h"

typedef struct { qmi_transport t; int phase, mode; uint16_t txn, msg; qmi_buf sent; } fake_transport;

static int fake_send(qmi_transport *t, uint32_t node, uint32_t port, const void *data, size_t n)
{
  fake_transport *f = (fake_transport *)t;
  if (port == QRTR_PORT_CTRL) return (int)n;
  assert(node == 7);
  qmi_msg m;
  assert(port == 9 && qmi_parse(data, n, &m) && m.type == QMI_REQUEST);
  f->txn = m.txn;
  f->msg = m.msg;
  memcpy(f->sent.data, data, n);
  f->sent.size = n;
  return (int)n;
}

static int fake_recv(qmi_transport *t, void *buf, size_t cap, uint32_t *node, uint32_t *port, int timeout_ms)
{
  fake_transport *f = (fake_transport *)t;
  (void)timeout_ms;
  *node = 7;
  if (f->phase == 0) {
    uint8_t *p = buf;
    assert(cap >= 20);
    memset(p, 0, 20);
    p[0] = 4; p[4] = 1; p[8] = 1; p[12] = 7; p[16] = 9;
    *port = QRTR_PORT_CTRL;
    f->phase++;
    return 20;
  }
  if (f->phase == 1) {
    memset(buf, 0, 20);
    ((uint8_t *)buf)[0] = 4; // QRTR_NEW_SERVER with a zero server ends the lookup.
    *port = QRTR_PORT_CTRL;
    f->phase++;
    return 20;
  }
  assert(cap >= QMI_BUF);
  qmi_buf response;
  if (f->msg != 0x85) {                       // StartNetwork, StopNetwork: mode is the QMI error, 0 a success
    qmi_msg_begin(&response, QMI_RESPONSE, f->txn, f->msg);
    qmi_tlv_u32(&response, 0x02, f->mode ? 1u | (uint32_t)f->mode << 16 : 0);
    if (!f->mode) qmi_tlv_u32(&response, 0x01, 0x1234);
    else qmi_tlv(&response, 0x11, (const uint8_t[]){ 6, 0, 33, 0 }, 4);
    qmi_msg_end(&response);
    memcpy(buf, response.data, response.size);
    *port = 9;
    return (int)response.size;
  }
  uint8_t result[4] = { (uint8_t)(f->mode == 3), 0, (uint8_t)(f->mode == 3 ? 17 : 0), 0 };
  qmi_msg_begin(&response, QMI_RESPONSE, f->txn, f->msg);
  qmi_tlv(&response, 0x02, result, sizeof result);
  if (f->mode == 0) {
    qmi_tlv(&response, 0x10, "internet", 8);
  } else if (f->mode == 4) {
    uint8_t apn[98];
    memset(apn, 'a', 63);
    apn[63] = '.';
    memset(apn + 64, 'b', 34);
    qmi_tlv(&response, 0x10, apn, sizeof apn);
  } else if (f->mode == 2) {
    // APN TLV claims a value longer than the response actually contains.
    qmi_tlv(&response, 0x10, "bad", 3);
    response.data[response.size - 5] = 0xff;
  }
  qmi_msg_end(&response);
  memcpy(buf, response.data, response.size);
  *port = 9;
  f->phase++;
  return (int)response.size;
}
static int fake_local(qmi_transport *t, uint32_t *node, uint32_t *port) { (void)t; *node = 1; *port = 2; return 0; }
static int fake_fd(qmi_transport *t) { (void)t; return -1; }
static void fake_close(qmi_transport *t) { (void)t; }

static void run_case(int mode, int expected)
{
  fake_transport f = { .t = { fake_send, fake_recv, fake_local, fake_fd, fake_close }, .mode = mode };
  int err = 0;
  qmi_client *c = qmi_client_open(&f.t, QMI_SVC_WDS, 100, &err);
  assert(c && !err);
  char apn[128] = "not-cleared";
  uint16_t qmi_err = 0;
  int rc = qmi_wds_get_lte_attach_apn(c, apn, sizeof apn, &qmi_err);
  assert(rc == expected);
  if (!rc && mode == 0) assert(!strcmp(apn, "internet"));
  if (!rc && mode == 4) {
    assert(strlen(apn) == 98 && apn[0] == 'a' && apn[63] == '.' && apn[97] == 'b');
  }
  if (rc) assert(!apn[0]);
  if (mode == 3) assert(qmi_err == 17);
  qmi_client_close(c);
}

static void has_tlv(const fake_transport *f, uint8_t id, const char *value)
{
  qmi_msg m;
  size_t n = 0;
  assert(qmi_parse(f->sent.data, f->sent.size, &m));
  const uint8_t *p = qmi_find(&m, id, &n);
  if (!value) assert(!p);
  else assert(p && n == strlen(value) && !memcmp(p, value, n));
}

static void run_calls(void)
{
  fake_transport f = { .t = { fake_send, fake_recv, fake_local, fake_fd, fake_close } };
  int err = 0;
  qmi_client *c = qmi_client_open(&f.t, QMI_SVC_WDS, 100, &err);
  assert(c && !err);
  qmi_wds_started started;
  qmi_wds_login login = { 3, "mms", "word" };
  uint16_t qmi_err = 0;
  assert(!qmi_wds_start_network(c, 0, "m3-world", &login, 0, &started, &qmi_err) && started.handle == 0x1234);
  has_tlv(&f, 0x14, "m3-world"); has_tlv(&f, 0x16, "\3"); has_tlv(&f, 0x17, "mms"); has_tlv(&f, 0x18, "word");
  login.auth = 0;
  for (int i = 0; i < 2; i++) {
    assert(!qmi_wds_start_network(c, 0, "internet", i ? &login : NULL, 0, &started, &qmi_err) && !started.have_reason);
    has_tlv(&f, 0x14, "internet"); has_tlv(&f, 0x16, NULL); has_tlv(&f, 0x17, NULL); has_tlv(&f, 0x18, NULL);
  }
  assert(!qmi_wds_stop_network(c, 0x1234, &qmi_err));
  f.mode = 0x0e;                              // refused, with the network's reason
  assert(qmi_wds_start_network(c, 0, "internet", NULL, 0, &started, &qmi_err) == -EREMOTEIO && qmi_err == 0x0e);
  assert(started.have_reason && started.verbose_type == 6 && started.verbose_reason == 33);
  assert(qmi_wds_stop_network(c, 0x1234, &qmi_err) == -EREMOTEIO && qmi_err == 0x0e);
  const int over[] = { 0x09, 0x0f, 0x1a };    // the call had ended before
  for (unsigned i = 0; i < 3; i++) {
    f.mode = over[i];
    assert(!qmi_wds_stop_network(c, 0x1234, &qmi_err) && !qmi_err);
  }
  qmi_client_close(c);
}

int main(void)
{
  run_calls();
  run_case(0, 0);          // valid plain APN string
  run_case(1, -EPROTO);    // absent APN TLV
  run_case(2, -EPROTO);    // malformed TLV length
  run_case(3, -EREMOTEIO); // modem refusal
  run_case(4, 0);          // 98-byte plain APN beginning with 'a'
  return 0;
}
